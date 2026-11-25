import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeBranch, makeMessage, makeSession, mockRpc, textPart, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
async function fixture(compact) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [],
    calls = [],
    pending = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const project = {
    id: 'progressive-project',
    name: '渐进加载',
    directory: '/fixture/progressive',
    archived: false,
  };
  const session = makeSession(`progressive-${compact}`, project.id);
  const other = makeSession(`other-${compact}`, project.id, { title: '另一个会话' });
  const otherMessage = makeMessage('other-message', other.id, [textPart('other-part', '另一个会话的正文')]);
  const history = Array.from({ length: 60 }, (_, i) =>
    makeMessage(
      `m-${i}`,
      session.id,
      [
        textPart(
          `p-${i}`,
          compact
            ? `消息 ${i}`
            : Array.from({ length: 6 }, () => `消息 ${i} ${'保持阅读位置。'.repeat(24)}`).join('\n\n'),
        ),
      ],
      { parent_id: i ? `m-${i - 1}` : null },
    ),
  );
  let serial = 0,
    rangeSerial = 0,
    active = 0,
    peak = 0;
  let gated = true;
  function range(messages) {
    const start = history.indexOf(messages[0]);
    return {
      range_id: `range-${++rangeSerial}`,
      branch_id: session.selected_branch_id,
      path_head: history.at(-1).id,
      start_depth: start,
      message_ids: messages.map((message) => message.id),
      before: start > 0 ? messages[0].id : null,
      after: null,
    };
  }
  await page.addInitScript(
    ({ project, session }) =>
      localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id })),
    { project, session },
  );
  await mockRpc(page, async (call, socket) => {
    calls.push(call);
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 16, instance_id: `progressive-${compact}` };
      case 'model/list':
        return { current: '', choices: [] };
      case 'subscription/unsubscribe':
      case 'subscription/releaseRange':
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        const isOther = scope.session_id === other.id;
        const messages =
          scope.kind === 'session'
            ? isOther
              ? [otherMessage]
              : history.slice(-call.params.history_limit)
            : [];
        return {
          subscription_id: String(++serial),
          snapshot: {
            scope,
            projects: scope.kind === 'projects' ? [project] : [],
            sessions: scope.kind === 'projects' ? [] : [session, other],
            branches:
              scope.kind === 'session'
                ? [makeBranch(isOther ? other.id : session.id, messages.at(-1).id)]
                : [],
            messages,
            history:
              scope.kind !== 'session'
                ? null
                : isOther
                  ? {
                      range_id: `other-${++rangeSerial}`,
                      branch_id: other.selected_branch_id,
                      path_head: otherMessage.id,
                      start_depth: 0,
                      message_ids: [otherMessage.id],
                      before: null,
                      after: null,
                    }
                  : range(messages),
          },
        };
      }
      case 'session/history': {
        peak = Math.max(peak, ++active);
        if (gated) await new Promise((resolve) => pending.push(resolve));
        const end = history.findIndex((message) => message.id === call.params.position.message_id);
        const messages = history.slice(Math.max(0, end - call.params.limit), end);
        socket.send(
          JSON.stringify({
            jsonrpc: '2.0',
            method: 'page',
            params: {
              subscription_id: call.params.subscription_id,
              request_id: call.params.request_id,
              page: {
                kind: 'history',
                range: range(messages),
                messages: messages.map((message) => ({
                  ...message,
                  parts: message.parts.map((part) => ({ ...part, durability: 'confirmed' })),
                })),
              },
            },
          }),
        );
        active--;
        return null;
      }
      default:
        throw new Error(`Unexpected ${call.method}`);
    }
  });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const historyCalls = () => calls.filter((call) => call.method === 'session/history');
  return {
    page,
    errors,
    historyCalls,
    pending,
    other,
    peak: () => peak,
    gate() {
      gated = true;
    },
    release() {
      gated = false;
      pending.splice(0).forEach((resolve) => resolve());
    },
  };
}
try {
  const short = await fixture(true);
  await short.page.waitForFunction(
    () => document.querySelector('.history-load-button')?.getAttribute('aria-busy') === 'true',
  );
  assert.equal(await short.page.locator('.conversation-list').getAttribute('data-message-count'), '5');
  assert.equal(
    short.pending.length,
    1,
    'Only one page is in flight while the first five messages remain readable',
  );
  short.release();
  await short.page.waitForFunction(() => {
    const host = document.querySelector('#conversation');
    return (
      host.scrollHeight > host.clientHeight &&
      document.querySelector('.history-load-button')?.getAttribute('aria-busy') === 'false'
    );
  });
  await frames(short.page);
  const count = Number(await short.page.locator('.conversation-list').getAttribute('data-message-count'));
  assert.ok(count > 5 && count < 60, 'Fill the viewport without fetching the entire transcript');
  assert.equal(short.peak(), 1);
  assert.ok(short.historyCalls().every((call) => call.params.limit === 5));
  const reads = short.historyCalls().length;
  await frames(short.page);
  assert.equal(short.historyCalls().length, reads, 'Stop fetching once the viewport is full');
  await short.page.setViewportSize({ width: 375, height: 1440 });
  await short.page.waitForFunction((initial) => {
    const host = document.querySelector('#conversation');
    return (
      Number(document.querySelector('.conversation-list')?.dataset.messageCount) > initial &&
      host.scrollHeight > host.clientHeight &&
      document.querySelector('.history-load-button')?.getAttribute('aria-busy') === 'false'
    );
  }, count);
  assert.ok(
    await short.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),
    'Narrow viewports stay within the screen',
  );
  assert.equal(short.peak(), 1, 'Resizing the viewport also loads pages serially');
  assert.deepEqual(short.errors, []);
  await short.page.close();

  const tall = await fixture(false);
  await tall.page.waitForFunction(
    () => document.querySelector('.conversation-list')?.dataset.messageCount === '5',
  );
  await frames(tall.page);
  assert.equal(tall.historyCalls().length, 0, 'Five long messages already fill the viewport');
  await tall.page.locator('#conversation').evaluate((host) => {
    host.scrollTop = 250;
    host.dispatchEvent(new Event('scroll'));
    const node = [...host.querySelectorAll('.conversation-step')].find(
      (node) => node.getBoundingClientRect().bottom > host.getBoundingClientRect().top,
    );
    window.progressiveAnchor = { node, top: node.getBoundingClientRect().top };
  });
  await tall.page.waitForFunction(
    () => document.querySelector('.history-load-button')?.getAttribute('aria-busy') === 'true',
  );
  assert.equal(tall.pending.length, 1);
  // The reader can continue scrolling while the older page is in flight.
  await tall.page.locator('#conversation').hover();
  await tall.page.mouse.wheel(0, -100);
  await tall.page.waitForFunction(() => document.querySelector('#conversation').scrollTop < 250);
  await tall.page.evaluate(() => {
    window.progressiveAnchor.top = window.progressiveAnchor.node.getBoundingClientRect().top;
  });
  assert.ok(
    await tall.page.locator('#conversation').evaluate((host) => host.scrollTop > 0),
    'Prefetch before reaching the top',
  );
  const draft = tall.page.locator('#message-input');
  await draft.fill('补页期间保留草稿');
  tall.release();
  await tall.page.waitForFunction(
    () => document.querySelector('.conversation-list')?.dataset.messageCount === '10',
  );
  await frames(tall.page);
  assert.ok(
    await tall.page.evaluate(
      () =>
        window.progressiveAnchor.node.isConnected &&
        Math.abs(window.progressiveAnchor.node.getBoundingClientRect().top - window.progressiveAnchor.top) <
          1,
    ),
    'Keep the same visible node and reading position',
  );
  assert.equal(await draft.inputValue(), '补页期间保留草稿');
  assert.ok(await draft.evaluate((node) => node === document.activeElement));
  assert.equal(tall.historyCalls().length, 1);
  assert.equal(tall.peak(), 1);
  tall.gate();
  await tall.page.locator('#conversation').evaluate((host) => {
    host.scrollTop = 250;
    host.dispatchEvent(new Event('scroll'));
  });
  await tall.page.waitForFunction(
    () => document.querySelector('.history-load-button')?.getAttribute('aria-busy') === 'true',
  );
  assert.equal(tall.pending.length, 1);
  await tall.page.locator(`.session-row[data-session="${tall.other.id}"]`).first().click();
  await tall.page.locator('#message-other-message').waitFor();
  await draft.fill('新会话的草稿');
  tall.release();
  await frames(tall.page);
  assert.equal(await tall.page.locator('#conversation').getAttribute('data-session'), tall.other.id);
  assert.equal(await tall.page.locator('.conversation-list').getAttribute('data-message-count'), '1');
  assert.equal(await draft.inputValue(), '新会话的草稿');
  assert.deepEqual(tall.errors, []);
  console.log(
    `PASS progressive history: initial 5, fill to ${count}, serial pages, stop when full, near-top prefetch, stable anchor and focused draft, late page after navigation`,
  );
} finally {
  await browser.close();
}
