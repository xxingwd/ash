import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  expandProcesses,
  makeBranch,
  makeMessage,
  makeSession,
  mockRpc,
  textPart,
  waitForApp,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const lines = (label, count) =>
  Array.from({ length: count }, (_, index) => `${label} ${index + 1}`).join('\n');
const userText = ['**Raw user input**\n' + lines('User first part', 16), lines('User second part', 16)];
const agentText = '**Raw Agent input**\n' + lines('Agent report', 28);
const finalText = lines('Final Assistant paragraph', 24).replaceAll('\n', '\n\n');

async function mount(page) {
  const project = { id: 'scroll-project', directory: '/fixture/scroll', name: 'Scroll', archived: false };
  const session = makeSession('scroll-session', project.id);
  const short = makeMessage('short', session.id, [textPart('short-text', 'Short input')], {
    role: 'user',
    execution: null,
    queue_order: '1',
    queue: { kind: 'claimed', by: 'execution' },
  });
  const earlier = makeMessage(
    'earlier',
    session.id,
    [textPart('earlier-text', lines('Earlier paragraph', 24).replaceAll('\n', '\n\n'))],
    {
      parent_id: short.id,
      reply_to: { session_id: session.id, message_id: short.id, part_id: null },
    },
  );
  const long = makeMessage(
    'long',
    session.id,
    userText.map((text, index) => textPart(`user-text-${index}`, text)),
    {
      role: 'user',
      parent_id: earlier.id,
      execution: null,
      queue_order: '2',
      queue: { kind: 'claimed', by: 'execution' },
    },
  );
  const output = makeMessage(
    'output',
    session.id,
    [{ id: 'receipt', body: { kind: 'received', input_ids: ['report'] } }, textPart('final', finalText)],
    {
      parent_id: long.id,
      reply_to: { session_id: session.id, message_id: long.id, part_id: null },
    },
  );
  const report = makeMessage('report', session.id, [textPart('report-text', agentText)], {
    role: 'user',
    mode: 'inject',
    execution: null,
    queue_order: '3',
    origin: {
      kind: 'agent_finished',
      execution: { session_id: 'child', message_id: 'child-execution', part_id: null },
      result: { kind: 'stopped', reason: 'end_turn' },
    },
    queue: {
      kind: 'consumed',
      by: { session_id: session.id, message_id: output.id, part_id: 'receipt' },
    },
  });
  await page.addInitScript(
    ({ project, session }) => {
      localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id }));
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: { writeText: async (text) => (window.copiedInput = text) },
      });
    },
    { project, session },
  );
  let serial = 0;
  const sockets = await mockRpc(page, (call) => {
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 15, instance_id: 'input-scroll' };
      case 'model/list':
        return { current: '', choices: [] };
      case 'subscription/unsubscribe':
      case 'subscription/releaseRange':
        return null;
      case 'subscription/subscribe':
        return {
          subscription_id: String(++serial),
          snapshot: {
            scope: call.params.scope,
            projects: call.params.scope.kind === 'projects' ? [project] : [],
            sessions: call.params.scope.kind === 'projects' ? [] : [session],
            messages: call.params.scope.kind === 'session' ? [short, earlier, long, output] : [],
            branches: call.params.scope.kind === 'session' ? [makeBranch(session.id, output.id)] : [],
          },
        };
      case 'session/inputs':
        assert.deepEqual(call.params.input_ids, [report.id]);
        return [sockets.messageView(report)];
      default:
        throw new Error(`Unexpected ${call.method}`);
    }
  });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5173');
  await waitForApp(page);
  await expandProcesses(page);
  await page.locator('[data-input="report"] .input-body').waitFor();
  await frames(page);
}

async function checkBudget(viewport, overflow) {
  const geometry = await viewport.evaluate((node) => {
    const style = getComputedStyle(node);
    const rect = node.getBoundingClientRect();
    const track = node.querySelector(':scope > .scroll-overlay > .scroll-track');
    const trackRect = track.getBoundingClientRect();
    return {
      height: node.clientHeight,
      contentHeight: node.scrollHeight,
      lineHeight: parseFloat(style.lineHeight),
      nativeGutter:
        rect.width -
        node.clientWidth -
        parseFloat(style.borderLeftWidth) -
        parseFloat(style.borderRightWidth),
      horizontalOverflow: node.scrollWidth > node.clientWidth,
      trackHidden: track.hidden,
      trackRight: trackRect.right - rect.right,
      trackWidth: trackRect.width,
      paddingRight: parseFloat(style.paddingRight),
    };
  });
  assert.ok(geometry.height <= geometry.lineHeight * 6 + 1, 'All parts share one six-line height budget');
  assert.equal(geometry.contentHeight > geometry.height + 1, overflow);
  assert.equal(geometry.trackHidden, !overflow, 'Only overflowing input needs a thumb');
  assert.ok(Math.abs(geometry.nativeGutter) <= 1, 'The scrollbar reserves no content width');
  assert.equal(geometry.horizontalOverflow, false);
  if (overflow) {
    assert.ok(Math.abs(geometry.trackRight) <= 1, 'Overlay track stays at the input viewport edge');
    assert.ok(geometry.trackWidth <= geometry.paddingRight, 'The thumb uses existing right-hand padding');
  } else {
    assert.ok(geometry.height < geometry.lineHeight * 2, 'Short input does not reserve six lines');
  }
}

async function checkInputScroll(page, viewport) {
  await viewport.evaluate((node) => {
    const outer = node.closest('.conversation');
    outer.scrollTop +=
      node.getBoundingClientRect().top - outer.getBoundingClientRect().top - outer.clientHeight / 2;
    node.scrollTop = 0;
    node.focus({ preventScroll: true });
  });
  await frames(page);
  const outer = page.locator('.conversation');
  const before = await outer.evaluate((node) => node.scrollTop);
  assert.ok(
    await outer.evaluate(
      (node) => node.scrollTop > 200 && node.scrollHeight - node.clientHeight - node.scrollTop > 200,
    ),
    'Outer history has room to scroll in both directions away from the pagination boundary',
  );
  const box = await viewport.boundingBox();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.wheel(0, 60);
  await page.waitForFunction((node) => node.scrollTop > 0, await viewport.elementHandle());
  assert.equal(await outer.evaluate((node) => node.scrollTop), before, 'Wheel scroll stays within the input');
  const area = viewport.locator('..');
  assert.equal(await area.evaluate((node) => node.classList.contains('scroll-active')), true);
  await checkBudget(viewport, true);

  await viewport.evaluate((node) => (node.scrollTop = 0));
  await page.keyboard.press('PageDown');
  await page.waitForFunction((node) => node.scrollTop > 0, await viewport.elementHandle());
  assert.equal(await viewport.evaluate((node) => document.activeElement === node), true);
  assert.equal(
    await outer.evaluate((node) => node.scrollTop),
    before,
    'PageDown scrolls the focused input, not history',
  );
  await page.keyboard.press('End');
  await page.waitForFunction(
    (node) => Math.abs(node.scrollTop + node.clientHeight - node.scrollHeight) <= 1,
    await viewport.elementHandle(),
  );
  await page.mouse.wheel(0, 60);
  await page.waitForFunction(({ node, before }) => node.scrollTop > before, {
    node: await outer.elementHandle(),
    before,
  });
  assert.ok(
    await viewport.evaluate((node) => Math.abs(node.scrollTop + node.clientHeight - node.scrollHeight) <= 1),
    'Wheel at the input bottom naturally scrolls outer history downward',
  );
  assert.ok(
    await outer.evaluate((node) => node.scrollTop > 200),
    'Chaining remains away from the history pagination boundary',
  );
  await page.keyboard.press('Home');
  await page.waitForFunction((node) => node.scrollTop === 0, await viewport.elementHandle());
  await frames(page);
  const beforeUp = await outer.evaluate((node) => node.scrollTop);
  const currentBox = await viewport.boundingBox();
  await page.mouse.move(currentBox.x + currentBox.width / 2, currentBox.y + currentBox.height / 2);
  await page.mouse.wheel(0, -60);
  await page.waitForFunction(({ node, before }) => node.scrollTop < before, {
    node: await outer.elementHandle(),
    before: beforeUp,
  });
  assert.equal(
    await viewport.evaluate((node) => node.scrollTop),
    0,
    'Wheel at the input top naturally scrolls outer history upward',
  );
  await page.waitForFunction(
    (node) => !node.parentElement.classList.contains('scroll-active'),
    await viewport.elementHandle(),
  );
  assert.equal(
    await viewport
      .locator(':scope > .scroll-overlay > .scroll-track')
      .evaluate((node) => getComputedStyle(node).pointerEvents),
    'none',
    'The idle scrollbar is not an invisible pointer target',
  );
}

try {
  for (const width of [1440, 375]) {
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({
        viewport: { width, height: width === 375 ? 812 : 960 },
        colorScheme,
      });
      try {
        const errors = [];
        page.on('pageerror', (error) => errors.push(error.message));
        await mount(page);
        const long = page.locator('#message-long .input-body');
        const short = page.locator('#message-short .input-body');
        const report = page.locator('[data-input="report"] .input-body');
        assert.deepEqual(
          await long.locator('.prose').allTextContents(),
          userText,
          'Every raw text part remains intact',
        );
        assert.equal(await long.locator('strong').count(), 0, 'User input stays plain text');
        assert.match(await report.locator('.prose').textContent(), /Agent report 28$/);
        assert.equal(await report.locator('a.input-source').getAttribute('href'), '/sessions/child');
        await checkBudget(short, false);
        await checkBudget(long, true);
        await checkBudget(report, true);
        await checkInputScroll(page, long);
        await checkInputScroll(page, report);

        const bubble = page.locator('#message-long .user-step');
        await bubble.hover();
        await bubble.getByRole('button', { name: '复制', exact: true }).click();
        await page.waitForFunction(() => typeof window.copiedInput === 'string');
        assert.equal(
          await page.evaluate(() => window.copiedInput),
          userText.join('\n'),
          'Copy includes all parts beyond the visible six lines',
        );
        const answer = page.locator('#message-output [data-step="text"] .markdown');
        assert.equal(await answer.locator('.input-body').count(), 0);
        assert.equal(await answer.locator('p').count(), 24, 'Final Assistant output remains fully rendered');
        assert.ok(
          await answer.evaluate(
            (node) => node.getBoundingClientRect().height > parseFloat(getComputedStyle(node).lineHeight) * 6,
          ),
          'Final Assistant output is not constrained to the input height',
        );
        await long.evaluate((node) => (node.scrollTop = 85));
        await report.evaluate((node) => (node.scrollTop = 105));
        await frames(page);
        await page.evaluate(() => {
          history.pushState(history.state, '', '/projects/scroll-project');
          dispatchEvent(new PopStateEvent('popstate', { state: history.state }));
        });
        await page.waitForFunction(() => !document.querySelector('#message-long'));
        await page.evaluate(() => {
          history.pushState(history.state, '', '/sessions/scroll-session');
          dispatchEvent(new PopStateEvent('popstate', { state: history.state }));
        });
        await page.waitForFunction(() => {
          const user = document.querySelector('#message-long .input-body');
          const agent = document.querySelector('[data-input="report"] .input-body');
          return user?.scrollTop === 85 && agent?.scrollTop === 105;
        });
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
        assert.deepEqual(errors, []);
      } finally {
        await page.close();
      }
    }
  }
  console.log(
    'User/Agent six-line input scrolling, native boundary chaining, full copy, restored reading positions, overlay geometry and unrestricted final output pass on desktop/mobile in light/dark',
  );
} finally {
  await browser.close();
}
