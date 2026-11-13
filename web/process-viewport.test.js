import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { chromium } from 'playwright';
import {
  makeMessage,
  mockConversation,
  textPart,
  toolPart,
  toolPreview,
  waitForApp,
  zeroUsage,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const longText = Array.from(
  { length: 45 },
  (_, index) => `Paragraph ${index}: current response content.`,
).join('\n\n');
const markdown =
  '# Shared heading\n\nShared paragraph **emphasis**.\n\n> Quoted paragraph with **emphasis**.\n\n```js\nconst value = 1;\n```';
const running = () => ({ kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage });
const finish = (message) => {
  message.execution = {
    ...message.execution,
    kind: 'finished',
    finished_at: new Date().toISOString(),
    result: { kind: 'stopped', reason: 'end_turn' },
  };
};
const tool = (id, completed = false) =>
  toolPart({
    id,
    name: 'bash',
    input: { command: `echo ${id}` },
    preview: toolPreview(`Execute ${id}`),
    ...(completed ? { result: { kind: 'ok', text: 'done', attachments: [] } } : {}),
  });
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));

async function windowState(entry) {
  await frames(entry.page());
  return entry.locator('.process-window').evaluate((node) => {
    const frame = node.closest('.process-frame');
    const steps = [...node.querySelectorAll(':scope > .conversation-step')];
    return {
      closed: frame?.dataset.collapsed === 'true',
      retainedHeight: parseFloat(frame.style.getPropertyValue('--retained-height')) || 0,
      cap: Math.min(18 * parseFloat(getComputedStyle(node).lineHeight), innerHeight * 0.54),
      client: node.clientHeight,
      scroll: node.scrollHeight,
      height: node.getBoundingClientRect().height,
      maxHeight:
        getComputedStyle(node).maxHeight === 'none' ? null : parseFloat(getComputedStyle(node).maxHeight),
      overflow: getComputedStyle(node).overflowY,
      children: steps.map((step) => ({
        id: step.querySelector('[data-part]')?.dataset.part,
        hidden: step.hidden,
        process: step.hasAttribute('data-process'),
        retained: step.hasAttribute('data-retained'),
        parent: step.parentElement === node,
        connected: step.isConnected,
        height: step.getBoundingClientRect().height,
      })),
    };
  });
}

function child(state, id) {
  const value = state.children.find((entry) => entry.id === id);
  assert.ok(value, `Step ${id} is in the process window`);
  return value;
}

async function expectParent(node, window, label) {
  assert.ok(
    await node.evaluate(
      (element, parent) =>
        element.isConnected && element.closest('.conversation-step')?.parentElement === parent,
      window,
    ),
    label,
  );
}

async function styleFingerprint(part) {
  return part.evaluate((root) => {
    const style = (node) => {
      if (!node) return null;
      const computed = getComputedStyle(node);
      return {
        size: computed.fontSize,
        weight: computed.fontWeight,
        lineHeight: computed.lineHeight,
        family: computed.fontFamily,
        color: computed.color,
        margin: computed.margin,
        padding: computed.padding,
      };
    };
    return {
      paragraph: style(root.querySelector('.markdown p')),
      heading: style(root.querySelector('.markdown :is(h1, h2, h3, h4, h5, h6)')),
      strong: style(root.querySelector('.markdown strong')),
      quote: style(root.querySelector('.markdown blockquote')),
      code: style(root.querySelector('.code-block')),
      card: style(root.querySelector('.code-card')),
      codeHeading: style(root.querySelector('.code-heading')),
    };
  });
}

async function rememberSelection(paragraph) {
  await paragraph.evaluate((node) => {
    const text = node.firstChild;
    const selection = getSelection();
    selection.setBaseAndExtent(text, 2, text, text.length - 2);
    window.viewportSelection = {
      anchor: selection.anchorNode,
      anchorOffset: selection.anchorOffset,
      focus: selection.focusNode,
      focusOffset: selection.focusOffset,
      text: selection.toString(),
    };
  });
}

async function expectSelection(page) {
  assert.ok(
    await page.evaluate(() => {
      const selection = getSelection();
      const saved = window.viewportSelection;
      return (
        selection.anchorNode === saved.anchor &&
        selection.anchorOffset === saved.anchorOffset &&
        selection.focusNode === saved.focus &&
        selection.focusOffset === saved.focusOffset &&
        selection.toString() === saved.text
      );
    }),
    'Selection nodes, offsets and text survive',
  );
  await page.evaluate(() => getSelection().removeAllRanges());
}

try {
  await mkdir('../tmp/ui-review', { recursive: true });
  for (const viewport of [
    { width: 1440, height: 960 },
    { width: 375, height: 812 },
  ])
    for (const colorScheme of ['light', 'dark']) {
      console.log(`Checking process viewport: ${viewport.width}px ${colorScheme}`);
      const page = await browser.newPage({ viewport, colorScheme, reducedMotion: 'reduce' });
      page.setDefaultTimeout(10000);
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      try {
        const fixture = await mockConversation(page, 'Existing body text');
        await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5301');
        await waitForApp(page);

        // One timeline owns every Step. Folding hides only the completed contiguous prefix,
        // keeps loaded running parts connected, and disposes history once the Message finishes.
        const message = makeMessage(
          'viewport-stable',
          'render-session',
          [
            {
              id: 'stable-thought',
              body: { kind: 'reasoning', text: 'Finished thought', elapsed_seconds: 1, finished: true },
            },
            textPart('stable-prefix', markdown),
            tool('stable-one'),
            tool('stable-two'),
            textPart('stable-tail', markdown),
          ],
          { parent_id: 'output-entry', execution: running() },
        );
        fixture.emit(message);
        const entry = page.locator('#message-viewport-stable');
        await entry.locator('[data-part="stable-tail"]').waitFor();
        const window = await entry.locator('.process-window').elementHandle();
        const thoughtNode = await entry.locator('[data-part="stable-thought"]').elementHandle();
        const prefixNode = await entry.locator('[data-part="stable-prefix"]').elementHandle();
        const oneNode = await entry.locator('[data-part="stable-one"]').elementHandle();
        const twoNode = await entry.locator('[data-part="stable-two"]').elementHandle();
        const tailNode = await entry.locator('[data-part="stable-tail"]').elementHandle();
        assert.equal(await entry.locator('.transcript-current').count(), 0, 'No split current region');
        assert.equal(await entry.locator('.process-window').count(), 1, 'One shared timeline window');
        let state = await windowState(entry);
        for (const id of ['stable-thought', 'stable-prefix', 'stable-one', 'stable-two', 'stable-tail'])
          assert.equal(child(state, id).parent, true, `${id} is a direct child of the one timeline`);
        for (const id of ['stable-thought', 'stable-prefix', 'stable-one', 'stable-two', 'stable-tail'])
          assert.equal(child(state, id).hidden, false, `${id} is visible while expanded`);
        assert.equal(child(state, 'stable-thought').process, true);
        assert.equal(child(state, 'stable-prefix').process, true);
        assert.equal(child(state, 'stable-one').retained, true);
        assert.equal(child(state, 'stable-two').retained, true);
        assert.equal(state.closed, false);

        // Text keeps normal body typography when its Step is folded into the process prefix.
        assert.deepEqual(
          await styleFingerprint(entry.locator('[data-part="stable-prefix"]')),
          await styleFingerprint(entry.locator('[data-part="stable-tail"]')),
          'Process Text and retained Text compute the same body and code style',
        );

        await entry.getByRole('button', { name: '收起过程', exact: true }).click();
        state = await windowState(entry);
        assert.equal(state.closed, true);
        assert.equal(child(state, 'stable-thought').hidden, true);
        assert.equal(child(state, 'stable-prefix').hidden, true);
        assert.equal(child(state, 'stable-one').hidden, false, 'An unfinished tool remains retained');
        assert.equal(child(state, 'stable-two').hidden, false);
        assert.equal(child(state, 'stable-tail').hidden, false);
        for (const { id, node } of [
          { id: 'stable-thought', node: thoughtNode },
          { id: 'stable-prefix', node: prefixNode },
          { id: 'stable-one', node: oneNode },
          { id: 'stable-two', node: twoNode },
          { id: 'stable-tail', node: tailNode },
        ]) {
          assert.equal(child(state, id).connected, true, `${id} survives a streaming fold`);
          await expectParent(node, window, `${id} keeps the single process parent while collapsed`);
        }
        message.parts.find((part) => part.id === 'stable-prefix').body.text =
          `${markdown}\n\nAdditional process text.`;
        fixture.emit(message);
        await page.waitForFunction(() =>
          document
            .querySelector('#message-viewport-stable [data-part="stable-prefix"]')
            ?.textContent.includes('Additional process text'),
        );
        state = await windowState(entry);
        assert.equal(child(state, 'stable-prefix').connected, true);
        assert.equal(child(state, 'stable-prefix').hidden, true, 'A loaded folded part stays alive');
        await expectParent(prefixNode, window, 'Streaming updates never recreate the folded part');

        await entry.getByRole('button', { name: '展开过程', exact: true }).click();
        state = await windowState(entry);
        assert.equal(child(state, 'stable-prefix').hidden, false);
        message.parts[message.parts.findIndex((part) => part.id === 'stable-one')] = tool('stable-one', true);
        fixture.emit(message);
        await page.waitForFunction(() =>
          document
            .querySelector('#message-viewport-stable [data-part="stable-one"]')
            ?.closest('.conversation-step')
            .hasAttribute('data-process'),
        );
        state = await windowState(entry);
        assert.equal(child(state, 'stable-one').process, true);
        assert.equal(child(state, 'stable-one').hidden, false);
        assert.equal(child(state, 'stable-two').retained, true);
        assert.equal(child(state, 'stable-two').hidden, false);
        await expectParent(oneNode, window, 'Out-of-order completion keeps the original tool Step');
        await expectParent(twoNode, window, 'An unfinished parallel tool keeps its parent');

        await entry.getByRole('button', { name: '收起过程', exact: true }).click();
        state = await windowState(entry);
        assert.equal(child(state, 'stable-one').hidden, true);
        assert.equal(child(state, 'stable-one').connected, true, 'Completed tool stays loaded while running');
        assert.equal(child(state, 'stable-two').hidden, false, 'Unfinished parallel tool stays protected');
        await expectParent(oneNode, window, 'Hidden completed tool remains in the same parent');

        // Selection pauses the fold while streaming instead of hiding the selected process text.
        await entry.getByRole('button', { name: '展开过程', exact: true }).click();
        const selectedParagraph = await entry
          .locator('[data-part="stable-prefix"] p')
          .first()
          .elementHandle();
        await rememberSelection(selectedParagraph);
        await entry.locator('.message-status').evaluate((node) => node.click());
        state = await windowState(entry);
        assert.equal(child(state, 'stable-thought').hidden, true, 'An unrelated earlier Step still folds');
        for (const id of ['stable-prefix', 'stable-one', 'stable-two', 'stable-tail'])
          assert.equal(
            child(state, id).hidden,
            false,
            `The selected continuous suffix stays visible: ${id} ${JSON.stringify(state)} selection=${await page.evaluate(() => getSelection().toString())}`,
          );
        await expectSelection(page);
        await page.waitForFunction(
          () =>
            document
              .querySelector('#message-viewport-stable [data-part="stable-prefix"]')
              ?.closest('.conversation-step').hidden,
        );
        state = await windowState(entry);
        assert.equal(child(state, 'stable-prefix').hidden, true, 'Clearing selection alone resumes folding');

        // Focus similarly holds the process open for the current execution.
        await entry.getByRole('button', { name: '展开过程', exact: true }).click();
        await entry.locator('[data-part="stable-one"] .tool-block').focus();
        await entry.locator('.message-status').evaluate((node) => node.click());
        state = await windowState(entry);
        for (const id of ['stable-thought', 'stable-prefix'])
          assert.equal(child(state, id).hidden, true, 'Unrelated earlier Steps still fold');
        for (const id of ['stable-one', 'stable-two', 'stable-tail'])
          assert.equal(child(state, id).hidden, false, 'The focused continuous suffix stays visible');
        assert.ok(
          await entry
            .locator('[data-part="stable-one"] .tool-block')
            .evaluate((node) => node === document.activeElement),
          'Fold keeps the focused control',
        );
        await entry.getByRole('button', { name: '展开过程', exact: true }).click();
        await entry.getByRole('button', { name: '收起过程', exact: true }).click();
        state = await windowState(entry);
        assert.equal(child(state, 'stable-prefix').hidden, true, 'Blurred process folds normally');

        // Completion keeps the tail Text node, parent and height; historical prefix may dispose.
        await entry.getByRole('button', { name: '展开过程', exact: true }).click();
        message.parts[message.parts.findIndex((part) => part.id === 'stable-two')] = tool('stable-two', true);
        fixture.emit(message);
        await page.waitForFunction(() =>
          document
            .querySelector('#message-viewport-stable [data-part="stable-two"]')
            ?.closest('.conversation-step')
            .hasAttribute('data-process'),
        );
        const tailParagraph = await entry.locator('[data-part="stable-tail"] p').first().elementHandle();
        const tailHeight = await tailNode.evaluate((node) => node.getBoundingClientRect().height);
        const tailParent = await tailNode.evaluateHandle((node) => node.parentElement);
        await rememberSelection(tailParagraph);
        finish(message);
        fixture.emit(message);
        await entry.locator('.message-result').getByText('Worked', { exact: true }).waitFor();
        state = await windowState(entry);
        assert.equal(state.closed, true);
        assert.equal(child(state, 'stable-tail').hidden, false);
        assert.equal(child(state, 'stable-tail').retained, true);
        assert.equal(
          state.children.some((item) =>
            ['stable-thought', 'stable-prefix', 'stable-one', 'stable-two'].includes(item.id),
          ),
          false,
          'Historical fold releases the process prefix',
        );
        assert.ok(
          await tailNode.evaluate(
            (node, { width, parent }) =>
              node.isConnected &&
              node.parentElement === parent &&
              node.closest('.conversation-step')?.parentElement ===
                document.querySelector('#message-viewport-stable .process-window') &&
              Math.abs(node.getBoundingClientRect().height - width) <= 1,
            { width: tailHeight, parent: tailParent },
          ),
          'Completion keeps the original tail Text node, parent and height',
        );
        await expectParent(tailNode, window, 'Tail keeps the same timeline Step parent after completion');
        assert.equal(
          await entry.locator('.message-status').getAttribute('aria-expanded'),
          'false',
          'Completion folds the process prefix',
        );
        await expectSelection(page);
        assert.equal(state.maxHeight, null);
        assert.equal(state.overflow, 'visible', 'A collapsed window is natural, not a clipped H viewport');
        assert.ok(Math.abs(state.height - state.retainedHeight) <= 2);

        await page.screenshot({
          path: `../tmp/ui-review/process-timeline-${viewport.width}-${colorScheme}.png`,
        });

        // Expanded height is max(H, retained span R); a long current Text pushes past H.
        const budget = makeMessage(
          'viewport-budget',
          'render-session',
          [
            {
              id: 'budget-thought',
              body: { kind: 'reasoning', text: 'Completed work', elapsed_seconds: 1, finished: true },
            },
            textPart('budget-history', longText),
            textPart('budget-tail', 'Short current response'),
          ],
          { parent_id: message.id, execution: running() },
        );
        fixture.emit(budget);
        const budgetEntry = page.locator('#message-viewport-budget');
        await budgetEntry.locator('[data-part="budget-tail"]').waitFor();
        const budgetWindow = await budgetEntry.locator('.process-window').elementHandle();
        const budgetTail = await budgetEntry.locator('[data-part="budget-tail"]').elementHandle();
        let budgetState = await windowState(budgetEntry);
        assert.equal(budgetState.closed, false);
        assert.equal(child(budgetState, 'budget-history').process, true);
        assert.equal(child(budgetState, 'budget-tail').retained, true);
        assert.ok(
          Math.abs(budgetState.retainedHeight - child(budgetState, 'budget-tail').height) <= 1,
          'R is exactly the retained contiguous span',
        );
        assert.ok(
          Math.abs(budgetState.client - budgetState.cap) <= 2,
          `A short retained span caps the open window at H: ${JSON.stringify(budgetState)}`,
        );
        assert.ok(budgetState.scroll > budgetState.client + 20, 'Completed history scrolls inside the cap');
        assert.equal(budgetState.overflow, 'auto');
        assert.ok(Math.abs(budgetState.maxHeight - budgetState.cap) <= 2);
        await page.screenshot({
          path: `../tmp/ui-review/process-window-${viewport.width}-${colorScheme}.png`,
        });
        await rememberSelection(
          await budgetEntry.locator('[data-part="budget-history"] p').last().elementHandle(),
        );
        const selectedBudgetState = await windowState(budgetEntry);
        assert.equal(child(selectedBudgetState, 'budget-history').process, true);
        assert.equal(child(selectedBudgetState, 'budget-history').retained, false);
        assert.ok(
          Math.abs(selectedBudgetState.retainedHeight - budgetState.retainedHeight) <= 1 &&
            Math.abs(selectedBudgetState.client - selectedBudgetState.cap) <= 2,
          'Selecting expanded process history does not inflate R or remove the H viewport cap',
        );
        await expectSelection(page);

        budget.parts.find((part) => part.id === 'budget-tail').body.text = longText;
        fixture.emit(budget);
        await page.waitForFunction(() => {
          const tail = document.querySelector('#message-viewport-budget [data-part="budget-tail"]');
          return tail && tail.getBoundingClientRect().height > innerHeight * 0.54;
        });
        budgetState = await windowState(budgetEntry);
        assert.ok(
          budgetState.retainedHeight > budgetState.cap,
          'A long current Text expands the retained span beyond H',
        );
        assert.ok(
          Math.abs(budgetState.client - Math.max(budgetState.cap, budgetState.retainedHeight)) <= 2,
          `Open height is max(H, R): ${JSON.stringify(budgetState)}`,
        );
        assert.ok(
          Math.abs(budgetState.maxHeight - Math.max(budgetState.cap, budgetState.retainedHeight)) <= 2,
        );
        await expectParent(budgetTail, budgetWindow, 'Growing the tail keeps one parent');

        await budgetEntry.getByRole('button', { name: '收起过程', exact: true }).click();
        budgetState = await windowState(budgetEntry);
        assert.equal(budgetState.closed, true);
        assert.equal(child(budgetState, 'budget-history').hidden, true);
        assert.equal(child(budgetState, 'budget-tail').hidden, false);
        assert.equal(budgetState.maxHeight, null);
        assert.equal(budgetState.overflow, 'visible');
        assert.ok(
          Math.abs(budgetState.height - budgetState.retainedHeight) <= 2,
          'A collapsed window keeps the natural R height instead of stretching to H',
        );
        await expectParent(budgetTail, budgetWindow, 'Collapsing a long tail never reparents it');

        const budgetParagraph = await budgetEntry
          .locator('[data-part="budget-tail"] p')
          .first()
          .elementHandle();
        await budgetParagraph.evaluate((node) => {
          const host = document.querySelector('#conversation');
          host.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -80 }));
          host.scrollTop += node.getBoundingClientRect().top - host.getBoundingClientRect().top - 80;
        });
        await frames(page);
        const readingTop = await budgetParagraph.evaluate((node) => node.getBoundingClientRect().top);
        const longHeight = await budgetParagraph.evaluate((node) => node.getBoundingClientRect().height);
        finish(budget);
        fixture.emit(budget);
        await budgetEntry.locator('.message-result').getByText('Worked', { exact: true }).waitFor();
        await frames(page);
        assert.ok(
          await budgetParagraph.evaluate(
            (node, { top, height }) =>
              node.isConnected &&
              !!node.closest('.process-window') &&
              Math.abs(node.getBoundingClientRect().top - top) <= 2 &&
              Math.abs(node.getBoundingClientRect().height - height) <= 1,
            { top: readingTop, height: longHeight },
          ),
          'Completion preserves the paused reading anchor and the tall tail height',
        );
        budgetState = await windowState(budgetEntry);
        assert.ok(Math.abs(budgetState.height - budgetState.retainedHeight) <= 2);

        // Large process history pages into the same window; the running tail never moves parents.
        const steps = Array.from({ length: 55 }, (_, index) => ({
          id: `page-${index}`,
          body: { kind: 'reasoning', text: `Step ${index}`, elapsed_seconds: 1, finished: true },
        }));
        const paged = makeMessage(
          'viewport-paged',
          'render-session',
          [...steps, textPart('page-tail', 'Stable page tail')],
          { parent_id: budget.id, execution: running() },
        );
        fixture.emit(paged);
        const pagedEntry = page.locator('#message-viewport-paged');
        await pagedEntry.locator('[data-part="page-tail"]').waitFor();
        const pagedWindow = await pagedEntry.locator('.process-window').elementHandle();
        await page.waitForFunction(
          () =>
            [...document.querySelectorAll('#message-viewport-paged [data-part]')].filter(
              (node) => node.dataset.part.startsWith('page-') && node.dataset.part !== 'page-tail',
            ).length === 49,
        );
        const pagedTail = await pagedEntry.locator('[data-part="page-tail"]').elementHandle();
        await expectParent(pagedTail, pagedWindow, 'Tail keeps the timeline parent before paging');
        await pagedEntry.getByRole('button', { name: '更早的步骤', exact: true }).click();
        await page.waitForFunction(
          () =>
            [...document.querySelectorAll('#message-viewport-paged [data-part]')].filter(
              (node) => node.dataset.part.startsWith('page-') && node.dataset.part !== 'page-tail',
            ).length === 55,
        );
        await frames(page);
        assert.ok(
          await pagedEntry
            .locator('.process-window')
            .evaluate((node) =>
              [...node.querySelectorAll(':scope > .conversation-step')].every(
                (step) => step.querySelector('[data-part]') && step.parentElement === node,
              ),
            ),
          'Every paged Step stays a direct child of the one timeline',
        );
        await expectParent(pagedTail, pagedWindow, 'Paging older history keeps the tail parent');
        await pagedEntry.getByRole('button', { name: '收起过程', exact: true }).click();
        let pagedState = await windowState(pagedEntry);
        assert.ok(
          pagedState.children.filter((item) => !item.hidden).every((item) => item.id === 'page-tail'),
          'Streaming collapse hides the whole completed prefix',
        );
        assert.equal(child(pagedState, 'page-tail').hidden, false);
        const pagedTailNode = await pagedEntry.locator('[data-part="page-tail"]').elementHandle();
        finish(paged);
        fixture.emit(paged);
        await pagedEntry.locator('.message-result').getByText('Worked', { exact: true }).waitFor();
        pagedState = await windowState(pagedEntry);
        assert.equal(child(pagedState, 'page-tail').hidden, false);
        assert.equal(pagedState.children.length, 1, 'Historical fold releases loaded prefix pages');
        assert.ok(
          await pagedTailNode.evaluate((node) => node.isConnected && !!node.closest('.process-window')),
          'Paged completion keeps the original tail node and parent',
        );

        // Completing while a process selection is active leases only that continuous suffix.
        const protectedMessage = makeMessage(
          'viewport-protected',
          'render-session',
          [
            {
              id: 'protected-thought',
              body: { kind: 'reasoning', text: 'Earlier work', elapsed_seconds: 1, finished: true },
            },
            textPart('protected-prefix', markdown),
            tool('protected-tool', true),
            textPart('protected-tail', 'Final retained answer'),
          ],
          { parent_id: paged.id, execution: running() },
        );
        fixture.emit(protectedMessage);
        const protectedEntry = page.locator('#message-viewport-protected');
        const protectedPrefix = protectedEntry.locator('[data-part="protected-prefix"]');
        await protectedPrefix.waitFor();
        const protectedNode = await protectedPrefix.elementHandle();
        const protectedTail = await protectedEntry.locator('[data-part="protected-tail"]').elementHandle();
        await rememberSelection(await protectedPrefix.locator('p').first().elementHandle());
        finish(protectedMessage);
        fixture.emit(protectedMessage);
        await protectedEntry.locator('.message-result').getByText('Worked', { exact: true }).waitFor();
        const protectedState = await windowState(protectedEntry);
        assert.equal(
          protectedState.children.some((item) => item.id === 'protected-thought'),
          false,
        );
        for (const id of ['protected-prefix', 'protected-tool', 'protected-tail'])
          assert.equal(child(protectedState, id).hidden, false, 'Completion preserves the selected suffix');
        assert.ok(await protectedNode.evaluate((node) => node.isConnected), 'Selected process node survives');
        await expectSelection(page);
        await protectedPrefix.waitFor({ state: 'detached' });
        assert.ok(
          await protectedTail.evaluate(
            (node) => node.isConnected && !node.closest('.conversation-step').hidden,
          ),
          'Releasing the completion lease keeps the original final Text',
        );
        assert.equal((await windowState(protectedEntry)).children.length, 1);

        // A completed focused suffix can transfer focus internally, then release without another event.
        const focusedMessage = makeMessage(
          'viewport-focused',
          'render-session',
          [
            {
              id: 'focused-thought',
              body: { kind: 'reasoning', text: 'Earlier work', elapsed_seconds: 1, finished: true },
            },
            tool('focused-one', true),
            tool('focused-two', true),
            textPart('focused-tail', 'Final focused answer'),
          ],
          { parent_id: protectedMessage.id, execution: running() },
        );
        fixture.emit(focusedMessage);
        const focusedEntry = page.locator('#message-viewport-focused');
        const firstFocused = focusedEntry.locator('[data-part="focused-one"] .tool-block');
        const nextFocused = focusedEntry.locator('[data-part="focused-two"] .tool-block');
        await firstFocused.waitFor();
        const firstFocusedNode = await firstFocused.elementHandle();
        const nextFocusedNode = await nextFocused.elementHandle();
        const focusedTail = await focusedEntry.locator('[data-part="focused-tail"]').elementHandle();
        await firstFocused.focus();
        finish(focusedMessage);
        fixture.emit(focusedMessage);
        await focusedEntry.locator('.message-result').getByText('Worked', { exact: true }).waitFor();
        let focusedState = await windowState(focusedEntry);
        assert.equal(
          focusedState.children.some((item) => item.id === 'focused-thought'),
          false,
        );
        for (const id of ['focused-one', 'focused-two', 'focused-tail'])
          assert.equal(child(focusedState, id).hidden, false);
        assert.ok(
          await firstFocusedNode.evaluate((node) => node.isConnected && node === document.activeElement),
          'Completion preserves the original focused control',
        );
        await nextFocused.focus();
        await firstFocused.waitFor({ state: 'detached' });
        assert.ok(
          await nextFocusedNode.evaluate((node) => node.isConnected && node === document.activeElement),
          'Internal focus transfer preserves the successor control without dropping its lease',
        );
        await focusedEntry.locator('.message-status').focus();
        await nextFocused.waitFor({ state: 'detached' });
        focusedState = await windowState(focusedEntry);
        assert.equal(focusedState.children.length, 1, 'Moving focus to status alone releases the process');
        assert.ok(
          await focusedTail.evaluate(
            (node) => node.isConnected && !node.closest('.conversation-step').hidden,
          ),
          'Focus lease release preserves the original final Text',
        );

        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
        assert.deepEqual(errors, []);
      } finally {
        await page.close();
      }
    }
  console.log(
    'One timeline, prefix-only folding, running keep-alive, max(H,R) height, stable Text identity, selection/focus pause and paged history pass',
  );
} finally {
  await browser.close();
}
