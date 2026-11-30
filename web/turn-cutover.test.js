// Real SQLite + production router only. Start the isolated browser_fixture separately.
// ASH_WEB_TEST_URL and ASH_WEB_TEST_SESSION come from its startup JSON.
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { chromium } from 'playwright';
import { waitForApp } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL;
const session = process.env.ASH_WEB_TEST_SESSION;
assert.ok(base && session, 'Set ASH_WEB_TEST_URL and ASH_WEB_TEST_SESSION from isolated fixture JSON');
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
context.setDefaultTimeout(30000);
const errors = [];
const packets = [];
const inbound = [];
const page = await context.newPage();
page.on('pageerror', (error) => errors.push(error.stack || error.message));
page.on('console', (message) => {
  if (message.type() === 'error') errors.push(message.text());
});
page.on('websocket', (socket) => {
  socket.on('framereceived', ({ payload }) => {
    try {
      inbound.push(JSON.parse(String(payload)));
    } catch {
      /* Ignore non-JSON transport frames. */
    }
  });
  socket.on('framesent', ({ payload }) => {
    try {
      packets.push(JSON.parse(String(payload)));
    } catch {
      /* Ignore non-JSON transport frames. */
    }
  });
});
const screenshotDir = process.env.ASH_WEB_SCREENSHOT_DIR || '/tmp/ash-turn-cutover-ui-review';
await mkdir(screenshotDir, { recursive: true });
async function screenshot(name) {
  await page.screenshot({ path: `${screenshotDir}/${name}.png`, fullPage: true });
}
async function submit(text) {
  const composer = page.locator('#message-input:visible');
  await composer.fill(text);
  await page.locator('#send:visible').click();
  return page
    .locator('.conversation-entry')
    .filter({ has: page.getByText(text, { exact: true }) })
    .last();
}
async function until(read, label) {
  const deadline = Date.now() + 30000;
  while (Date.now() < deadline) {
    const value = read();
    if (value) return value;
    await page.waitForTimeout(50);
  }
  throw new Error(`Timed out waiting for ${label}`);
}

if (process.env.ASH_WEB_TEST_PHASE === 'prefix') {
  try {
    await checkPrefixMerge();
  } catch (error) {
    await screenshot('prefix-failure').catch(() => {});
    console.error('Browser errors:', errors);
    throw error;
  } finally {
    const restore = process.env.ASH_WEB_RESTORE_BRANCH;
    if (restore) {
      const selector = page.locator('[aria-label="会话分支"]').first();
      await selector.waitFor();
      if ((await selector.innerText()).trim() !== restore) {
        await selector.click();
        const option = page.getByRole('option', { name: restore, exact: true });
        console.log('restoring partial branch', restore, await option.getAttribute('data-key'));
        await option.click();
        await selector.getByText(restore).waitFor();
      } else console.log('partial branch already selected', restore);
    }
    await context.close();
    await browser.close();
  }
} else
  try {
    console.log('phase: open session');
    await page.goto(`${base}/sessions/${encodeURIComponent(session)}`);
    console.log('phase: page loaded');
    await waitForApp(page);
    console.log('phase: app ready');
    const conversation = page.locator('.conversation:visible').first();
    const existingStop = page.getByRole('button', { name: '停止执行' });
    if (await existingStop.count()) {
      await existingStop.click();
      await page.waitForFunction(() => !document.querySelector('button[aria-label="停止执行"]'));
    }
    console.log('phase: preexisting execution stopped');
    await conversation.locator('[data-turn]').first().waitFor();
    // Real history pagination: reach the older reading boundary, not a synthetic RPC response.
    for (
      let pageIndex = 0;
      pageIndex < 50 && !(await conversation.getByText('history seed 00', { exact: true }).count());
      pageIndex++
    ) {
      console.log(
        'history page',
        pageIndex,
        JSON.stringify(
          await conversation.evaluate((host) => ({
            top: host.scrollTop,
            height: host.scrollHeight,
            client: host.clientHeight,
            first: host.querySelector('[data-turn]')?.getAttribute('data-turn'),
            error: host.querySelector('[role=alert]')?.textContent,
          })),
        ),
        'history calls',
        packets.filter((p) => p.method === 'session/history').length,
      );
      const first = await conversation.locator('[data-turn]').first().getAttribute('data-turn');
      await conversation.hover();
      await page.mouse.wheel(0, -10000);
      await page
        .waitForFunction(
          (previous) => {
            const firstTurn = document.querySelector('.conversation [data-turn]');
            return firstTurn?.getAttribute('data-turn') !== previous;
          },
          first,
          { timeout: 2000 },
        )
        .catch(() => {});
    }
    await conversation.getByText('history seed 00', { exact: true }).waitFor({ timeout: 30000 });
    await screenshot('history-desktop');

    console.log('phase: history complete');
    // An indefinitely held stream exposes a live prefix to selection and a real cancellation path.
    const held = await submit('hold');
    const paragraph = held.locator('.markdown p').filter({ hasText: 'Held prefix' }).first();
    await paragraph.waitFor();
    const handle = await paragraph.elementHandle();
    assert.ok(handle);
    await paragraph.evaluate((node) => {
      const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
      const text = walker.nextNode();
      if (!text) throw new Error('held prefix has no text node');
      const selection = getSelection();
      selection.setBaseAndExtent(text, 0, text, Math.min(11, text.length));
      window.__cutoverSelection = {
        anchor: selection.anchorNode,
        focus: selection.focusNode,
        start: selection.anchorOffset,
        end: selection.focusOffset,
        text: selection.toString(),
      };
    });
    await held.getByText('stream-05', { exact: false }).waitFor({ timeout: 90000 });
    assert.equal(
      await handle.evaluate((node) => node.isConnected),
      true,
      'streaming keeps the same paragraph connected',
    );
    assert.deepEqual(
      await page
        .evaluate(() => {
          const value = window.__cutoverSelection;
          const selection = getSelection();
          return {
            text: selection.toString(),
            sameAnchor: value.anchor === selection.anchorNode,
            sameFocus: value.focus === selection.focusNode,
            start: selection.anchorOffset,
            end: selection.focusOffset,
            expected: value.text,
            expectedStart: value.start,
            expectedEnd: value.end,
          };
        })
        .then(({ text, sameAnchor, sameFocus, start, end, expected, expectedStart, expectedEnd }) => ({
          text,
          sameAnchor,
          sameFocus,
          start,
          end,
          expected,
          expectedStart,
          expectedEnd,
        })),
      await page.evaluate(() => {
        const value = window.__cutoverSelection;
        return {
          text: value.text,
          sameAnchor: true,
          sameFocus: true,
          start: value.start,
          end: value.end,
          expected: value.text,
          expectedStart: value.start,
          expectedEnd: value.end,
        };
      }),
      'UTF-16 selection nodes and offsets survive live append',
    );
    await screenshot('held-selection');
    await page.evaluate(() => getSelection().removeAllRanges());
    await page.getByRole('button', { name: '停止执行' }).click();
    await held.locator('.message-status').first().waitFor();
    await page.waitForFunction(() => !document.querySelector('button[aria-label="停止执行"]'));

    console.log('phase: held stream complete');
    // 120 real read calls yield an oversized process and real paginated overview data.
    console.log('phase: long process');
    const long = await submit('process long');
    const process = long.locator('.process-window').first();
    await process.waitFor();
    await page.waitForFunction(
      () =>
        [...document.querySelectorAll('.conversation-entry')]
          .filter((entry) => entry.textContent.includes('process long'))
          .at(-1)
          ?.querySelectorAll('[data-item]').length >= 8,
      null,
      { timeout: 90000 },
    );
    const stableItem = process.locator('[data-item]').first();
    const stableHandle = await stableItem.elementHandle();
    assert.ok(stableHandle, 'the running process exposes an Item to protect');
    await stableItem.evaluate((node) => {
      const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
      let text;
      while ((text = walker.nextNode()) && !text.textContent.trim()) {}
      if (!text) throw new Error('the process Item has no selectable text');
      const selection = getSelection();
      selection.setBaseAndExtent(text, 0, text, Math.min(3, text.length));
      window.__processIdentity = {
        node,
        anchor: selection.anchorNode,
        text: selection.toString(),
        disconnected: false,
      };
      const observer = new MutationObserver(() => {
        if (!node.isConnected) window.__processIdentity.disconnected = true;
      });
      observer.observe(document.querySelector('.conversation'), { childList: true, subtree: true });
      window.__processIdentity.observer = observer;
    });
    assert.ok(
      await page.evaluate(() => window.__processIdentity.text),
      'the protected process selection is nonempty',
    );
    await page.waitForFunction(
      () =>
        /(?:[3-9][0-9]|1[0-2][0-9]) 次工具调用/.test(
          [...document.querySelectorAll('.conversation-entry')]
            .filter((entry) => entry.textContent.includes('process long'))
            .at(-1)?.textContent ?? '',
        ),
      null,
      { timeout: 90000 },
    );
    assert.deepEqual(
      await page.evaluate(() => {
        const saved = window.__processIdentity;
        return {
          connected: saved.node.isConnected,
          disconnected: saved.disconnected,
          sameAnchor: getSelection().anchorNode === saved.anchor,
          selection: getSelection().toString(),
          expected: saved.text,
        };
      }),
      {
        connected: true,
        disconnected: false,
        sameAnchor: true,
        selection: await page.evaluate(() => window.__processIdentity.text),
        expected: await page.evaluate(() => window.__processIdentity.text),
      },
      'a protected Item and its selection survive live group growth and page merges',
    );
    await page.evaluate(() => {
      window.__processIdentity.observer.disconnect();
      getSelection().removeAllRanges();
    });
    const geometry = await process.evaluate((node) => {
      const style = getComputedStyle(node);
      const row = parseFloat(style.lineHeight);
      const gap = parseFloat(style.rowGap);
      const slot = row + gap;
      return {
        height: node.clientHeight,
        cap: Math.floor(Math.min(18, (innerHeight * 0.54 + gap) / slot)) * slot - gap,
        scrollWidth: node.scrollWidth,
        clientWidth: node.clientWidth,
        overflow: style.overflowY,
        scrollbar: style.scrollbarWidth,
      };
    });
    assert.ok(
      geometry.height <= geometry.cap + 2,
      `process height ${geometry.height} exceeds ${geometry.cap}`,
    );
    assert.equal(geometry.overflow, 'auto');
    assert.equal(geometry.scrollbar, 'none');
    assert.ok(
      geometry.scrollWidth <= geometry.clientWidth + 1,
      'overlay scrolling does not steal content width',
    );
    await process.hover();
    const beforeWheel = await process.evaluate((node) => node.scrollTop);
    await page.mouse.wheel(0, -400);
    if (beforeWheel > 0)
      await page.waitForFunction(
        ({ id, before }) => {
          const item = document.querySelector(`[data-turn="${id}"] .process-window`);
          return item && item.scrollTop < before;
        },
        { id: await long.getAttribute('data-turn'), before: beforeWheel },
      );
    const position = await process.evaluate((node) => node.scrollTop);
    const firstVisible = await process.evaluateHandle((host) => {
      const bounds = host.getBoundingClientRect();
      return [...host.querySelectorAll('[data-item]')].find((node) => {
        const rect = node.getBoundingClientRect();
        return rect.bottom > bounds.top && rect.top < bounds.bottom;
      });
    });
    const visibleElement = firstVisible.asElement();
    assert.ok(visibleElement, 'process has a visible Item after scrolling');
    const readAnchor = () =>
      visibleElement.evaluate((node) => {
        const host = node.closest('.process-window');
        return {
          connected: node.isConnected,
          top: host ? node.getBoundingClientRect().top - host.getBoundingClientRect().top : null,
          scrollTop: host?.scrollTop ?? null,
          id: node.dataset.item,
        };
      });
    const before = await readAnchor();
    await page.waitForFunction(
      () =>
        /(?:[7-9][0-9]|1[0-2][0-9]) 次工具调用/.test(
          [...document.querySelectorAll('.conversation-entry')]
            .filter((entry) => entry.textContent.includes('process long'))
            .at(-1)?.textContent ?? '',
        ),
      null,
      { timeout: 90000 },
    );
    const after = await readAnchor();
    console.log('process scroll anchor', JSON.stringify({ before, after }));
    assert.ok(
      after.connected && Math.abs(after.top - before.top) <= 4,
      `user scroll pause retains visible Item position: ${JSON.stringify({ before, after })}`,
    );
    await long
      .getByText('Long fixture finished: all reads complete.', { exact: false })
      .waitFor({ timeout: 90000 });
    const collapsedStatus = long.getByRole('button', { name: '展开执行过程' });
    await collapsedStatus.getByText('120 次工具调用', { exact: true }).waitFor();
    assert.ok(position >= 0);
    await long.getByRole('button', { name: '展开执行过程' }).click();
    await long.getByRole('button', { name: '展开过程分组' }).first().click();
    await process.waitFor();
    assert.ok(
      (await process.locator('[data-item]').count()) < 100,
      'large process must keep a bounded mounted window',
    );
    assert.match(await long.locator('[data-process-group] > button').first().innerText(), /120 次工具调用/);
    await screenshot('long-process-desktop');

    console.log('phase: long process complete');
    // The product exposes primary and board preview sequentially, not simultaneously.
    // Observe real detail range leases as the primary pane unmounts and later resumes.
    const tool = process
      .locator('[data-item]')
      .filter({ has: page.locator('.tool-card') })
      .first();
    await tool.scrollIntoViewIfNeeded();
    const detailId = await tool.getAttribute('data-item');
    const priorRequests = packets.length;
    await tool.locator('.tool-name').click();
    const detailRequest = await until(
      () =>
        packets
          .slice(priorRequests)
          .find((packet) => packet.method === 'session/itemDetail' && packet.params.item_id === detailId),
      'primary tool detail request',
    );
    const detailPage = await until(
      () =>
        inbound.find(
          (packet) =>
            packet.method === 'page' &&
            packet.params.request_id === detailRequest.params.request_id &&
            packet.params.page.kind === 'item_detail',
        ),
      'primary tool detail page',
    );
    const detailRange = detailPage.params.page.range_id;
    await page.getByRole('link', { name: '看板' }).click();
    await page.locator(`.agent-card[data-session="${session}"] .agent-card-title`).first().click();
    await page.locator('.conversation-pane[data-pane="preview"]').waitFor();
    await until(
      () =>
        packets.find(
          (packet) => packet.method === 'subscription/releaseRange' && packet.params.range_id === detailRange,
        ),
      'primary detail range release on pane switch',
    );
    await screenshot('board-preview');
    await page.locator(`[data-sidebar-projects] .session-row[data-session="${session}"]`).click();
    await page.locator('.conversation-pane[data-pane="primary"]').waitFor();
    await long.getByText('process long', { exact: true }).waitFor();

    console.log('phase: board preview complete');
    // Fork after the user Item: inspect the real outgoing request, then verify the new branch excludes its suffix.
    const input = long.locator('[data-item]').filter({ hasText: 'process long' }).first();
    const inputId = await input.getAttribute('data-item');
    const turnId = await long.getAttribute('data-turn');
    await long.hover();
    await long.getByRole('button', { name: '从此输入分支' }).click();
    await page.waitForFunction(() => document.querySelector('.conversation') !== null);
    await expectForkPacket(packets, turnId, inputId);
    await page.waitForFunction((turn) => {
      const entry = document.querySelector(`[data-turn="${turn}"]`);
      return (
        entry?.textContent.includes('process long') &&
        !entry.textContent.includes('Long fixture finished: all reads complete.')
      );
    }, turnId);
    const partialStatus = long.locator('.message-status');
    await partialStatus.getByText('已加载', { exact: true }).waitFor();
    assert.equal(await partialStatus.getByText('120 次工具调用', { exact: true }).count(), 0);
    await screenshot('partial-fork');

    await page.setViewportSize({ width: 390, height: 844 });
    await page.waitForFunction(() => document.documentElement.scrollWidth <= innerWidth + 1);
    await screenshot('narrow');
    assert.deepEqual(errors, [], `browser errors: ${errors.join('\n')}`);
    console.log('Real Turn/Item browser checks passed; screenshots:', screenshotDir);
  } catch (error) {
    await screenshot('failure').catch(() => {});
    console.error('Browser errors:', errors);
    console.error(
      'Observed request methods:',
      packets.map((packet) => packet.method),
    );
    throw error;
  } finally {
    await context.close();
    await browser.close();
  }

async function expectForkPacket(packets, turnId, itemId) {
  for (let attempt = 0; attempt < 300; attempt++) {
    const fork = packets.findLast((packet) => packet.method === 'session/fork');
    if (fork) {
      const serialized = JSON.stringify(fork.params);
      assert.ok(
        serialized.includes('through_item') && serialized.includes(turnId) && serialized.includes(itemId),
        `exact fork cursor: ${serialized}`,
      );
      return;
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  throw new Error('No real session/fork request observed');
}

async function checkPrefixMerge() {
  const beforeIds = new Set();
  let deferred;
  await page.routeWebSocket('**/rpc', (socket) => {
    const server = socket.connectToServer();
    socket.onMessage((raw) => {
      const packet = JSON.parse(String(raw));
      if (packet.method === 'session/groupItems' && packet.params.position.kind === 'before')
        beforeIds.add(packet.params.request_id);
      server.send(raw);
    });
    server.onMessage((raw) => {
      const packet = JSON.parse(String(raw));
      if (packet.method === 'page' && beforeIds.has(packet.params.request_id) && !deferred) {
        deferred = () => socket.send(raw);
        return;
      }
      socket.send(raw);
    });
  });
  await page.goto(`${base}/sessions/${encodeURIComponent(session)}`);
  await waitForApp(page);
  const selector = page.locator('[aria-label="会话分支"]').first();
  await selector.waitFor();
  const selectedBranch = (await selector.innerText()).trim();
  let originalBranch;
  let requestStart = 0;
  if (selectedBranch !== '分支 1') {
    originalBranch = selectedBranch;
    requestStart = packets.length;
    await selector.click();
    await page.getByRole('option', { name: '分支 1', exact: true }).click();
  }
  let turn = page.locator('.conversation-entry').filter({ hasText: 'process long' }).last();
  await turn.waitFor({ timeout: 30000 });
  const turnId = await turn.getAttribute('data-turn');
  turn = page.locator(`[data-turn="${turnId}"]`);
  const status = turn.getByRole('button', { name: '展开执行过程' });
  await status.getByText('120 次工具调用', { exact: true }).waitFor();
  assert.ok(
    !packets.some((packet) => packet.method === 'session/timeline' && packet.params.turn_id === turnId),
    'a collapsed history Turn shows its tool count without requesting the directory',
  );
  await status.click();
  await turn.locator('[data-process-group]').getByText('120 次工具调用', { exact: true }).waitFor();
  await turn.getByRole('button', { name: '展开过程分组' }).first().click();
  const latestRequest = await until(
    () =>
      packets
        .slice(requestStart)
        .find(
          (packet) =>
            packet.method === 'session/groupItems' &&
            packet.params.turn_id === turnId &&
            packet.params.position.kind === 'latest',
        ),
    'real latest group Item page request',
  );
  const latestPage = await until(
    () =>
      inbound.find(
        (packet) =>
          packet.method === 'page' &&
          packet.params.request_id === latestRequest.params.request_id &&
          packet.params.page.kind === 'items',
      ),
    'real latest Item page',
  );
  const latestItems = latestPage.params.page.page.items;
  assert.ok(
    latestItems.length && latestPage.params.page.page.range.before,
    'latest page must have an earlier cursor',
  );
  const priorFirst = latestItems[0].id;
  const process = turn.locator('.process-window').first();
  await process.waitFor();
  await process.locator('[data-item]').nth(2).waitFor();
  await process.hover();
  await page.mouse.wheel(0, -10000);
  await until(() => deferred, 'real before-page response held for selection');
  const selection = await process.evaluate((host) => {
    const viewport = host.getBoundingClientRect();
    const candidates = [...host.querySelectorAll('[data-item]')].filter((node) => {
      const rect = node.getBoundingClientRect();
      return rect.bottom > viewport.top && rect.top < viewport.bottom && node.textContent.trim();
    });
    const node = candidates[1];
    if (!node) throw new Error('need a non-first visible process Item');
    const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
    let text;
    while ((text = walker.nextNode()) && !text.textContent.trim()) {}
    if (!text) throw new Error('visible Item has no selectable text');
    const selection = getSelection();
    selection.setBaseAndExtent(text, 0, text, Math.min(3, text.length));
    const record = {
      node,
      anchor: selection.anchorNode,
      focus: selection.focusNode,
      start: selection.anchorOffset,
      end: selection.focusOffset,
      text: selection.toString(),
      removed: false,
    };
    record.observer = new MutationObserver((records) => {
      for (const mutation of records)
        for (const removed of mutation.removedNodes)
          if ((removed === node || removed.contains(node)) && !node.isConnected) record.removed = true;
    });
    record.observer.observe(document.querySelector('.conversation'), { subtree: true, childList: true });
    window.__prefixMerge = record;
    return {
      id: node.dataset.item,
      top: node.getBoundingClientRect().top - viewport.top,
      scrollTop: host.scrollTop,
      text: record.text,
    };
  });
  assert.ok(selection.text, 'selection must be nonempty');
  console.log('prefix before', JSON.stringify({ turnId, priorFirst, selection }));
  deferred();
  const beforeRequest = await until(
    () =>
      packets.find(
        (packet) =>
          packet.method === 'session/groupItems' &&
          packet.params.turn_id === turnId &&
          packet.params.position.kind === 'before',
      ),
    'actual before-page request',
  );
  const beforePage = await until(
    () =>
      inbound.find(
        (packet) =>
          packet.method === 'page' &&
          packet.params.request_id === beforeRequest.params.request_id &&
          packet.params.page.kind === 'items',
      ),
    'actual earlier Item page',
  );
  const earlierItems = beforePage.params.page.page.items;
  assert.ok(
    earlierItems.length && earlierItems[0].position < latestItems[0].position,
    'backend returned a real earlier page',
  );
  const newFirst = earlierItems[0].id;
  await page.waitForFunction(
    ({ id, prefix }) => {
      const node = document.querySelector(`[data-item="${id}"]`);
      const window = node?.closest('.process-window');
      return !!window?.querySelector(`[data-item="${prefix}"]`);
    },
    { id: selection.id, prefix: newFirst },
    { timeout: 30000 },
  );
  const after = await page.evaluate(() => {
    const saved = window.__prefixMerge;
    const selection = getSelection();
    const host = saved.node.closest('.process-window');
    const result = {
      connected: saved.node.isConnected,
      removed: saved.removed,
      sameAnchor: selection.anchorNode === saved.anchor,
      sameFocus: selection.focusNode === saved.focus,
      start: selection.anchorOffset,
      end: selection.focusOffset,
      text: selection.toString(),
      top: saved.node.getBoundingClientRect().top - host.getBoundingClientRect().top,
      scrollTop: host.scrollTop,
      first: host.querySelector('[data-item]')?.dataset.item,
    };
    saved.observer.disconnect();
    return result;
  });
  console.log('prefix after', JSON.stringify({ newFirst, after }));
  assert.notEqual(newFirst, priorFirst, 'real earlier page changes the group prefix');
  assert.ok(
    after.connected && !after.removed,
    'original Item and ancestors were never removed during prefix merge',
  );
  assert.ok(
    after.sameAnchor &&
      after.sameFocus &&
      after.start === 0 &&
      after.end === Math.min(3, selection.text.length) &&
      after.text === selection.text,
    'selection nodes and offsets survive page merge',
  );
  assert.ok(
    Math.abs(after.top - selection.top) <= 4,
    `visible anchor remains stable after page merge: ${JSON.stringify({ selection, after })}`,
  );
  await screenshot('prefix-merge');
  if (originalBranch && originalBranch !== '分支 1') {
    await page.locator('[aria-label="会话分支"]').first().click();
    await page.getByRole('option', { name: originalBranch, exact: true }).click();
    await page.locator('[aria-label="会话分支"]').first().getByText(originalBranch).waitFor();
  }
  assert.deepEqual(errors, []);
  console.log('Real process prefix merge passed');
}
