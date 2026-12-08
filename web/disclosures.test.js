import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import {
  mockTurnConversation,
  conversationTurn,
  conversationItem,
  messageItem,
} from './test-fixtures/conversation.js';

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false, watch: null },
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const paragraphs = (prefix) => Array.from({ length: 50 }, (_, i) => `${prefix} paragraph ${i}`).join('\n\n');
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const width of [1440, 375])
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({
        viewport: { width, height: 960 },
        colorScheme,
        reducedMotion: 'reduce',
      });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      try {
        const turn = conversationTurn('disclosures', { running: true });
        const tools = Array.from({ length: 24 }, (_, i) =>
          conversationItem(turn.id, `tool-${i}`, i, {
            kind: 'tool',
            call_id: `call-${i}`,
            name: 'bash',
            phase: 'finished',
            description: `echo ${i}`,
            resource: null,
            waiting_for_agent: false,
          }),
        );
        const summary = conversationItem(
          turn.id,
          'summary',
          25,
          {
            kind: 'summary',
            phase: 'finished',
            text: paragraphs('Summary'),
          },
          'temporary',
        );
        const context = conversationItem(
          turn.id,
          'context',
          27,
          {
            kind: 'context',
            text: 'Context disclosure rule',
          },
          'temporary',
        );
        const items = [
          ...tools,
          messageItem(turn.id, 'between', 24, 'Between process groups'),
          summary,
          messageItem(turn.id, 'after', 26, 'After summary'),
          context,
        ];
        const details = tools.map((item, i) => ({
          ...item,
          body: {
            kind: 'tool',
            call_id: item.body.call_id,
            name: 'bash',
            input: { command: `echo ${i}` },
            result: {
              Ok: {
                text: Array.from({ length: 80 }, (_, j) => `Output line ${j}`).join('\n'),
                attachments: [],
              },
            },
          },
        }));
        details.push({
          ...summary,
          body: {
            kind: 'summary',
            progress: {
              kind: 'finished',
              text: paragraphs('Summary'),
              elapsed_seconds: 1,
              covered: { kind: 'end_of_turn', turn_id: turn.id },
            },
          },
        });
        details.push({
          ...context,
          body: {
            kind: 'context',
            update: {
              kind: 'instructions',
              files: [{ path: '/workspace/AGENTS.md', body: 'Context disclosure rule' }],
            },
          },
        });
        const fixture = await mockTurnConversation(page, {
          session: { active_turn_id: turn.id },
          turns: [turn],
          items,
          details,
        });
        await page.goto(server.resolvedUrls.local[0]);
        const entry = page.locator('[data-turn="disclosures"]');
        const groups = entry.locator('[data-process-group]');
        await groups.first().waitFor();
        const win = entry.locator('.process-window');
        assert.equal(await win.count(), 1, 'the Turn owns a single process viewport');
        assert.equal(await win.locator('[data-process-group]').count(), 3, 'all groups share that viewport');
        const firstControl = groups.first().getByRole('button', { name: /过程分组/ });
        if ((await firstControl.getAttribute('aria-expanded')) === 'false') await firstControl.click();
        await win.evaluate((node) => {
          node.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -50 }));
          node.scrollTop = 0;
        });
        await win.locator('[data-item="tool-0"]').waitFor();
        assert.ok(
          await win.evaluate((node) => node.scrollHeight > node.clientHeight),
          'collapsed tools overflow the capped process viewport',
        );
        await win.evaluate((node) => {
          node.scrollTop = 0;
        });
        const tool = win.locator('[data-item="tool-0"] .tool-name');
        await tool.scrollIntoViewIfNeeded();
        await frames(page);
        const conversation = page.locator('#conversation');
        const before = await conversation.evaluate((node) => node.scrollTop);
        const original = await tool.elementHandle();
        await tool.click();
        await win.locator('[data-item="tool-0"] .tool-text').first().waitFor();
        await frames(page);
        assert.ok(
          Math.abs((await conversation.evaluate((node) => node.scrollTop)) - before) <= 1,
          'opening a nested tool does not scroll the conversation',
        );
        assert.ok(
          await original.evaluate((node) => node.isConnected && node === document.activeElement),
          'opening keeps the trigger node and focus',
        );
        assert.ok(
          await tool.evaluate((node) => {
            const a = node.getBoundingClientRect(),
              b = node.closest('.process-window').getBoundingClientRect();
            return a.top >= b.top - 1 && a.bottom <= b.bottom + 1;
          }),
          'inner process reveals the expanded tool trigger',
        );
        await tool.click();
        await frames(page);
        const group = groups.nth(1);
        const groupControl = group.getByRole('button', { name: /过程分组/ });
        await groupControl.waitFor();
        if ((await groupControl.getAttribute('aria-expanded')) === 'false') await groupControl.click();
        const summaryItem = entry.locator('[data-item="summary"]');
        const trigger = summaryItem.getByRole('button', { name: '摘要' });
        await trigger.waitFor();
        await trigger.click();
        const markdown = summaryItem.locator('.markdown');
        await markdown.waitFor();
        assert.equal(await trigger.getAttribute('aria-expanded'), 'true');
        await frames(page);
        assert.ok(
          await win.evaluate(
            (node) => node.scrollHeight > node.clientHeight && node.clientHeight <= innerHeight * 0.54 + 1,
          ),
          'the shared viewport still caps the combined height after expanding a second group',
        );
        assert.equal(await win.locator('[data-process-group] > .process-frame:visible').count(), 2);
        assert.deepEqual(
          await win.evaluate((node) =>
            Array.from(node.querySelectorAll('*'))
              .filter(
                (child) =>
                  child.scrollHeight > child.clientHeight + 1 &&
                  /^(auto|scroll|overlay)$/.test(getComputedStyle(child).overflowY),
              )
              .map((child) => child.className),
          ),
          [],
          'expanded groups do not create nested vertical scrollports',
        );
        assert.ok(
          await trigger.evaluate((node) => {
            const content = document.getElementById(node.getAttribute('aria-controls'));
            return (
              content && !content.hidden && content.contains(node.parentElement.querySelector('.markdown'))
            );
          }),
          'summary associates the disclosure control with its mounted Markdown',
        );
        assert.deepEqual(
          await markdown.evaluate((node) => {
            const frame = getComputedStyle(node.closest('.disclosure-content'));
            return {
              border: frame.borderLeftWidth,
              padding: frame.paddingLeft,
              margin: frame.marginTop,
              contentMargin: getComputedStyle(node).marginInlineStart,
            };
          }),
          { border: '1px', padding: '12px', margin: '4px', contentMargin: '0px' },
          'summary uses the shared disclosure frame without extra indentation',
        );
        const summaryNode = await markdown.elementHandle();
        const triggerNode = await trigger.elementHandle();
        await frames(page);
        const outerTop = await conversation.evaluate((node) => node.scrollTop);
        const nextSummary = {
          ...summary,
          body: { ...summary.body, text: summary.body.text + '\n\nUpdated summary' },
        };
        items[25] = nextSummary;
        fixture.event({
          kind: 'items_changed',
          session_id: 'render-session',
          turn_id: turn.id,
          item_ids: [nextSummary.id],
        });
        await page.waitForFunction(async () =>
          (await import('/src/store.ts')).facts
            .content('render-session')
            .items.get('summary')
            ?.body.text.endsWith('Updated summary'),
        );
        await frames(page);
        assert.equal(
          await conversation.evaluate((node) => node.scrollTop),
          outerTop,
          'passive summary update does not scroll the conversation',
        );
        assert.ok(
          await triggerNode.evaluate((node) => node.isConnected),
          'summary trigger survives passive update',
        );
        await trigger.click();
        await markdown.waitFor({ state: 'detached' });
        assert.equal(
          await summaryNode.evaluate((node) => node.isConnected),
          false,
          'collapsing releases summary Markdown',
        );
        await trigger.press('Enter');
        await markdown.waitFor();
        assert.equal(await trigger.getAttribute('aria-expanded'), 'true');
        assert.ok(
          await trigger.evaluate((node) => node === document.activeElement),
          'keyboard reopening keeps focus',
        );
        await groupControl.click();
        await groupControl.click();
        await markdown.waitFor();
        assert.equal(
          await trigger.getAttribute('aria-expanded'),
          'true',
          'summary disclosure survives process remount',
        );

        const contextGroupControl = groups.nth(2).getByRole('button', { name: /过程分组/ });
        await contextGroupControl.waitFor();
        if ((await contextGroupControl.getAttribute('aria-expanded')) === 'false')
          await contextGroupControl.click();
        const contextItem = entry.locator('[data-item="context"]');
        const contextTrigger = contextItem.getByRole('button', { name: '上下文更新' });
        await contextTrigger.waitFor();
        await contextTrigger.focus();
        await contextTrigger.press('Enter');
        await contextItem.getByText('Context disclosure rule', { exact: true }).waitFor();
        assert.equal(await contextTrigger.getAttribute('aria-expanded'), 'true');
        assert.ok(
          await contextTrigger.evaluate((node) => {
            const content = document.getElementById(node.getAttribute('aria-controls'));
            return (
              content && !content.hidden && content.contains(node.parentElement.querySelector('.markdown'))
            );
          }),
          'context associates its trigger with visible content',
        );
        const contextNode = await contextTrigger.elementHandle();
        const nextContext = { ...context, body: { ...context.body, text: 'Updated context rule' } };
        items[27] = nextContext;
        fixture.event({
          kind: 'items_changed',
          session_id: 'render-session',
          turn_id: turn.id,
          item_ids: [nextContext.id],
        });
        await contextItem.getByText('Updated context rule', { exact: true }).waitFor();
        assert.ok(
          await contextNode.evaluate((node) => node.isConnected && node === document.activeElement),
          'passive context update preserves trigger identity and focus',
        );
        assert.equal(await contextTrigger.getAttribute('aria-expanded'), 'true');
        await contextTrigger.press('Space');
        assert.equal(await contextTrigger.getAttribute('aria-expanded'), 'false');
        await contextItem.locator('.markdown').waitFor({ state: 'detached' });
        await contextTrigger.press('Enter');
        await contextItem.locator('.markdown').waitFor();
        await contextGroupControl.click();
        await contextGroupControl.click();
        await contextItem.locator('.markdown').waitFor();
        assert.equal(
          await contextTrigger.getAttribute('aria-expanded'),
          'true',
          'context disclosure survives process remount',
        );
        assert.deepEqual(errors, []);
      } finally {
        await page.close();
      }
    }
  for (const width of [1440, 375]) await disclosureAtTail(browser, width);
  console.log('Native nested disclosure focus, layout, summary and context updates pass');
} finally {
  await browser?.close();
  await server.close();
}

async function disclosureAtTail(browser, width) {
  const page = await browser.newPage({ viewport: { width, height: 812 }, reducedMotion: 'reduce' });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  try {
    const earlier = conversationTurn('earlier');
    const live = conversationTurn('tail', {
      parent: { kind: 'end_of_turn', turn_id: earlier.id },
      running: true,
    });
    const tools = Array.from({ length: 18 }, (_, i) =>
      conversationItem(live.id, `tail-tool-${i}`, i, {
        kind: 'tool',
        call_id: `tail-call-${i}`,
        name: 'bash',
        phase: 'finished',
        description: 'Check scroll position',
        resource: null,
        waiting_for_agent: false,
      }),
    );
    await mockTurnConversation(page, {
      session: { active_turn_id: live.id },
      turns: [earlier, live],
      items: [messageItem(earlier.id, 'long-history', 0, paragraphs('History')), ...tools],
    });
    await page.goto(server.resolvedUrls.local[0]);
    const entry = page.locator('[data-turn="tail"]');
    const control = entry.locator('.message-status-toggle');
    const process = entry.locator('.process-window');
    const firstTool = process.locator('[data-item="tail-tool-0"]');
    const host = page.locator('#conversation');
    const back = page.locator('#scroll-bottom');
    const geometry = () =>
      control.evaluate((button) => {
        const host = button.closest('.conversation');
        return {
          y: button.getBoundingClientRect().top,
          top: host.scrollTop,
          end: host.scrollHeight - host.clientHeight,
        };
      });
    await process.locator('[data-process-group] > button').click();
    await firstTool.waitFor();
    await control.click();
    await process.waitFor({ state: 'hidden' });
    await host.evaluate((node) => {
      node.scrollTop = node.scrollHeight;
    });
    await frames(page);
    const collapsed = await geometry();
    assert.ok(collapsed.end > 0 && Math.abs(collapsed.top - collapsed.end) <= 1, JSON.stringify(collapsed));
    await control.click();
    await firstTool.waitFor();
    await frames(page);
    assert.ok(Math.abs((await geometry()).y - collapsed.y) <= 1, 'Opening does not move the trigger');
    await back.click();
    await frames(page);
    const expanded = await geometry();
    assert.ok(expanded.top - collapsed.top > 100, 'The expanded process adds real scrolling space');
    const samples = await control.evaluate(async (button) => {
      button.focus({ preventScroll: true });
      button.click();
      const ys = [];
      for (let i = 0; i < 5; i++) {
        await new Promise((resolve) => requestAnimationFrame(resolve));
        ys.push(button.getBoundingClientRect().top);
      }
      return ys;
    });
    await process.waitFor({ state: 'hidden' });
    const spacerHeight = () => host.evaluate((node) => parseFloat(getComputedStyle(node, '::after').height));
    assert.ok(
      samples.every((y) => Math.abs(y - expanded.y) <= 1),
      `Closing holds the trigger: ${samples}`,
    );
    assert.ok((await spacerHeight()) > 100, 'The main viewport temporarily preserves its scroll range');
    assert.ok(await control.evaluate((button) => button === document.activeElement));
    await control.press('Enter');
    await firstTool.waitFor();
    await frames(page);
    assert.ok(Math.abs((await geometry()).y - expanded.y) <= 1, 'Reopening consumes the temporary space');
    await control.press('Enter');
    await process.waitFor({ state: 'hidden' });
    await frames(page);
    const padded = await geometry();
    const padding = await spacerHeight();
    assert.equal(await back.getAttribute('aria-hidden'), 'true', 'The padded tail is still the bottom');
    await host.hover({ position: { x: 10, y: 20 } });
    await page.mouse.wheel(0, 24);
    await frames(page);
    assert.deepEqual(await geometry(), padded, 'A small downward scroll at the tail does not move the view');
    assert.equal(await spacerHeight(), padding);

    await page.mouse.wheel(0, -48);
    await frames(page);
    const partiallyUnpadded = await geometry();
    assert.ok(Math.abs(partiallyUnpadded.top - (padded.top - 48)) <= 1);
    assert.ok(Math.abs((await spacerHeight()) - (padding - 48)) <= 1, 'Only unused space is removed');
    await page.mouse.wheel(0, 24);
    await frames(page);
    assert.deepEqual(await geometry(), partiallyUnpadded, 'Reversing near the padded tail does not snap');

    await page.mouse.wheel(0, -(padding + 100));
    await back.waitFor({ state: 'visible' });
    const history = await geometry();
    assert.equal(await spacerHeight(), 0, 'Scrolling back into history safely removes the remaining space');
    await page.mouse.wheel(0, 24);
    await frames(page);
    assert.ok(Math.abs((await geometry()).top - (history.top + 24)) <= 1, 'Scrolling down follows the wheel');
    await page.mouse.wheel(0, padding + 300);
    await back.waitFor({ state: 'hidden' });
    const returned = await geometry();
    assert.ok(Math.abs(returned.end - collapsed.end) <= 1 && Math.abs(returned.top - returned.end) <= 1);
    assert.equal(await spacerHeight(), 0, 'Returning to the real bottom removes the temporary space');
    assert.deepEqual(errors, []);
  } finally {
    await page.close();
  }
}
