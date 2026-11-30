import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { makeTurnSession, mockTurnRpc, turnSnapshot, waitForApp, zeroUsage } from './test-helpers.js';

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
  const session = makeTurnSession('scroll-session', project.id);
  const cursor = (turn_id) => ({ kind: 'end_of_turn', turn_id });
  const turns = ['short', 'earlier', 'long', 'output'].map((id, index, ids) => ({
    id,
    session_id: session.id,
    branch_id: session.selected_branch_id,
    created_at: session.created_at,
    state: {
      kind: 'finished',
      execution: 'conversation',
      parent: index ? cursor(ids[index - 1]) : null,
      started_at: session.created_at,
      finished_at: session.created_at,
      result: { kind: 'stopped', reason: 'end_turn' },
      usage: zeroUsage,
      consumed_through: null,
    },
    has_output: true,
    stats: { tool_calls: 0, edited_files: 0, coverage: 'complete' },
  }));
  const item = (id, turn_id, position, source, texts) => ({
    id,
    turn_id,
    position,
    durability: 'confirmed',
    body: {
      kind: 'message',
      source,
      content: texts.map((text) => ({ kind: 'text', text, truncated: false })),
      submission: null,
      reply_to: null,
      has_detail: false,
    },
  });
  const items = [
    item('short-input', 'short', 0, { kind: 'user' }, ['Short input']),
    item('earlier-output', 'earlier', 0, { kind: 'assistant' }, [
      lines('Earlier paragraph', 24).replaceAll('\n', '\n\n'),
    ]),
    item('long-input', 'long', 0, { kind: 'user' }, userText),
    item(
      'report-input',
      'output',
      0,
      {
        kind: 'agent_finished',
        execution: { session_id: 'child', turn_id: 'child-execution' },
        result: { kind: 'stopped', reason: 'end_turn' },
      },
      [agentText],
    ),
    item('final-output', 'output', 1, { kind: 'assistant' }, [finalText]),
  ];
  await page.addInitScript(
    ({ session }) => {
      localStorage.setItem('ash.last-session', JSON.stringify({ id: session.id }));
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: { writeText: async (text) => (window.copiedInput = text) },
      });
    },
    { session },
  );
  let serial = 0;
  await mockTurnRpc(page, (call) => {
    switch (call.method) {
      case 'model/list':
        return { current: '', choices: [] };
      case 'subscription/unsubscribe':
      case 'subscription/releaseRange':
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        const snapshot = turnSnapshot(scope, [project], [session]);
        if (scope.kind === 'session') {
          snapshot.branches[0].head = { kind: 'fixed', cursor: cursor('output') };
          Object.assign(snapshot, {
            turns,
            items,
            history: {
              range_id: 'history',
              branch_id: session.selected_branch_id,
              visible_cursor: cursor('output'),
              visible_ends: turns.map((turn) => cursor(turn.id)),
              messages_complete: true,
              turn_ids: turns.map((turn) => turn.id),
              before: null,
              after: null,
            },
          });
        }
        return { subscription_id: String(++serial), snapshot };
      }
      default:
        throw new Error(`Unexpected ${call.method}`);
    }
  });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5173');
  await waitForApp(page);
  await page.locator('[data-item="report-input"] .input-body').waitFor();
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
  const bottomBox = await viewport.boundingBox();
  await page.mouse.move(bottomBox.x + bottomBox.width / 2, bottomBox.y + bottomBox.height / 2);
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
        const long = page.locator('[data-item="long-input"] .input-body');
        const short = page.locator('[data-item="short-input"] .input-body');
        const report = page.locator('[data-item="report-input"] .input-body');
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
        await checkInputScroll(page, long);

        const bubble = page.locator('[data-turn="long"]');
        await bubble.hover();
        await bubble.getByRole('button', { name: '复制', exact: true }).click();
        await page.waitForFunction(() => typeof window.copiedInput === 'string');
        assert.equal(
          await page.evaluate(() => window.copiedInput),
          userText.join('\n'),
          'Copy includes all parts beyond the visible six lines',
        );
        const answer = page.locator('[data-item="final-output"] .markdown');
        assert.equal(await answer.locator('.input-body').count(), 0);
        assert.equal(await answer.locator('p').count(), 24, 'Final Assistant output remains fully rendered');
        assert.ok(
          await answer.evaluate(
            (node) => node.getBoundingClientRect().height > parseFloat(getComputedStyle(node).lineHeight) * 6,
          ),
          'Final Assistant output is not constrained to the input height',
        );
        await long.evaluate((node) => (node.scrollTop = 85));
        await frames(page);
        await page.evaluate(() => {
          history.pushState(history.state, '', '/projects/scroll-project');
          dispatchEvent(new PopStateEvent('popstate', { state: history.state }));
        });
        await page.waitForFunction(() => !document.querySelector('[data-item="long-input"]'));
        await page.evaluate(() => {
          history.pushState(history.state, '', '/sessions/scroll-session');
          dispatchEvent(new PopStateEvent('popstate', { state: history.state }));
        });
        await page.waitForFunction(() => {
          const user = document.querySelector('[data-item="long-input"] .input-body');
          return user?.scrollTop === 85;
        });
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
        assert.deepEqual(errors, []);
      } finally {
        await page.close();
      }
    }
  }
  console.log(
    'User six-line input scrolling and Agent attribution, native boundary chaining, full copy, restored reading positions, overlay geometry and unrestricted final output pass on desktop/mobile in light/dark',
  );
} finally {
  await browser.close();
}
