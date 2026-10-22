import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { makeSession, mockRpc, waitForApp, zeroUsage } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = { id: 'composer-project', directory: '/fixture/composer', name: 'Composer', archived: false };
let session = makeSession('composer-session', project.id);
let registration = 0,
  finishSend,
  finishStop,
  sends = 0,
  stops = 0;
const subscriptions = new Map();
const publish = () => {
  for (const [subscription_id, { socket, scope }] of subscriptions) {
    if (scope.kind !== 'projects')
      socket.send(
        JSON.stringify({
          jsonrpc: '2.0',
          method: 'event',
          params: { subscription_id, event: { kind: 'session', view: session } },
        }),
      );
  }
};
await page.addInitScript(
  ({ project, session }) =>
    localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id })),
  { project, session },
);
await mockRpc(page, async (call, socket) => {
  switch (call.method) {
    case 'initialize':
      return { protocol_version: 1 };
    case 'model/list':
      return {
        current: 'fixture/coding',
        choices: [
          {
            id: 'fixture/coding',
            name: 'A very long provider and model display name',
            provider: 'fixture',
            current: true,
            recent: true,
          },
        ],
      };
    case 'subscription/subscribe': {
      const scope = call.params.scope,
        subscription_id = String(++registration);
      subscriptions.set(subscription_id, { socket, scope });
      return {
        subscription_id,
        snapshot: {
          scope,
          projects: scope.kind === 'projects' ? [project] : [],
          sessions: scope.kind === 'projects' ? [] : [session],
          messages: [],
          branches: [],
        },
      };
    }
    case 'subscription/unsubscribe':
      subscriptions.delete(call.params.subscription_id);
      return null;
    case 'session/send':
      sends++;
      await new Promise((resolve) => {
        finishSend = resolve;
      });
      session = {
        ...session,
        revision: '2',
        active_message_id: 'active',
      };
      publish();
      return null;
    case 'session/cancel':
      stops++;
      await new Promise((resolve) => {
        finishStop = resolve;
      });
      session = { ...session, revision: '3', active_message_id: null };
      publish();
      return null;
    default:
      throw new Error(`Unexpected composer RPC: ${call.method}`);
  }
});
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  for (const theme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme: theme });
    for (const viewport of [
      { width: 1440, height: 960 },
      { width: 375, height: 812 },
      { width: 320, height: 812 },
      { width: 812, height: 375 },
    ]) {
      await page.setViewportSize(viewport);
      await page.locator('#message-input').fill('');
      const geometry = await page.locator('#composer').evaluate((node) => {
        const input = node.querySelector('textarea'),
          footer = node.querySelector('.composer-footer');
        const row = parseFloat(getComputedStyle(input).lineHeight);
        return {
          row,
          input: input.getBoundingClientRect().height,
          footer: footer.getBoundingClientRect().height,
          send: node.querySelector('#send').getBoundingClientRect().height,
          model: node.querySelector('.model-trigger').getBoundingClientRect().height,
          right: node.getBoundingClientRect().right,
          bottom: node.getBoundingClientRect().bottom,
          overflow: document.documentElement.scrollWidth > innerWidth,
        };
      });
      assert.equal(geometry.input, geometry.row * 2, 'The input reserves two equal rows');
      assert.equal(geometry.footer, geometry.row, 'The model and actions share the input line height');
      assert.equal(geometry.send, geometry.row);
      assert.equal(geometry.model, geometry.row);
      assert.ok(
        geometry.right <= viewport.width && geometry.bottom <= viewport.height && !geometry.overflow,
        'The composer fits with a long model name',
      );
      if (viewport.width <= 1050) assert.ok(geometry.send >= 44, 'Mobile controls retain touch targets');
    }
  }
  await page.locator('#composer input[type="file"]').setInputFiles({
    name: 'note.rs',
    mimeType: 'text/plain',
    buffer: Buffer.from('fn main() {}'),
  });
  await page.locator('.composer-file').filter({ hasText: 'note.rs' }).waitFor();
  assert.equal(await page.locator('#draft-count').count(), 0, 'The composer does not count characters');
  await page.getByRole('button', { name: '移除 note.rs', exact: true }).click();
  await page.locator('.composer-file').waitFor({ state: 'detached' });
  await page.locator('#message-input').fill('Start working');
  await page.locator('#send').click();
  await page.locator('#send[aria-label="正在发送消息"] .loading-spinner').waitFor();
  assert.equal(await page.locator('#send').isDisabled(), true, 'A pending submission cannot be repeated');
  await page.locator('#message-input').press('Enter');
  assert.equal(sends, 1);
  finishSend();
  const running = page.locator('#send[aria-label="停止执行"] .loading-spinner');
  await running.waitFor();
  assert.equal(await page.locator('#message-input').inputValue(), '');
  assert.equal(
    await running.evaluate((node) => getComputedStyle(node).animationName),
    'spin',
    'Execution displays a rotating indicator',
  );
  await page.emulateMedia({ reducedMotion: 'reduce' });
  assert.equal(await running.evaluate((node) => getComputedStyle(node).animationName), 'none');
  await page.locator('#message-input').fill('Keep this draft');
  await page.getByRole('button', { name: '添加到执行队列', exact: true }).waitFor();
  await page.locator('.composer-stop').click();
  await page.locator('#send[aria-label="正在停止"] .loading-spinner').waitFor();
  assert.equal(stops, 1);
  finishStop();
  await page.locator('#send[aria-label="发送消息"] svg').waitFor();
  assert.equal(
    await page.locator('#message-input').inputValue(),
    'Keep this draft',
    'Stopping preserves the next draft',
  );
  assert.deepEqual(errors, []);
  console.log(
    'Three equal composer rows, light/dark responsive layout, send/execution spinners, reduced motion and draft-preserving stop pass',
  );
} finally {
  await browser.close();
}
