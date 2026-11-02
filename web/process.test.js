import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import {
  makeMessage,
  textPart,
  toolPart,
  zeroUsage,
  mockConversation,
  waitForApp,
  toolPreview,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const runningTool = (id) =>
  toolPart({ id, name: 'bash', input: { command: `echo ${id}` }, preview: toolPreview(`echo ${id}`) });
const completedTool = (id) =>
  toolPart({
    id,
    name: 'bash',
    preview: toolPreview(`echo ${id}`),
    input: { command: `echo ${id}` },
    result: { kind: 'ok', text: 'done', attachments: [] },
  });
const finish = (message) => ({
  ...message.execution,
  kind: 'finished',
  finished_at: new Date().toISOString(),
  result: { kind: 'stopped', reason: 'end_turn' },
});
try {
  await mkdir('../tmp/ui-review', { recursive: true });
  for (const viewport of [
    { width: 1440, height: 960 },
    { width: 375, height: 812 },
  ]) {
    for (const colorScheme of ['light', 'dark']) {
      console.log(`Checking process transitions: ${viewport.width}px ${colorScheme}`);
      const page = await browser.newPage({ viewport, colorScheme });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      page.on('console', (event) => {
        if (event.type() === 'warning' && /created outside a `createRoot` or `render`/.test(event.text()))
          errors.push(event.text());
      });
      const fixture = await mockConversation(page, 'Earlier final answer');
      await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5301');
      await waitForApp(page);
      const thought = {
        id: 'thought',
        body: { kind: 'reasoning', text: 'Planning next steps', elapsed_seconds: 1, finished: false },
      };
      const message = makeMessage('process', 'render-session', [thought], {
        parent_id: 'output-entry',
        execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
      });
      fixture.emit(message);
      const entry = page.locator('#message-process');
      const thoughtNode = await entry.locator('.thought-block').elementHandle();
      await entry.locator('.thought-block').waitFor();
      assert.equal(
        await entry
          .locator('.thought-block')
          .evaluate((n) => n.hasAttribute('data-expanded') && !n.closest('.process-window')),
        true,
      );
      const status = entry.locator('.message-status');
      const statusNode = await status.elementHandle();
      assert.equal(await status.evaluate((n) => n.tagName), 'BUTTON');
      assert.equal(await status.isDisabled(), true, 'A status without process content is not actionable');
      assert.equal(
        await status.evaluate((n) => getComputedStyle(n).opacity),
        '1',
        'Status-only execution remains readable',
      );
      const middle = textPart('middle', 'Working on the change\n\n```js\nconst value = 1;\n```');
      thought.body.finished = true;
      message.parts.push(middle);
      fixture.emit(message);
      const text = entry.locator('[data-part="middle"]');
      await text.waitFor();
      assert.equal(
        await thoughtNode.evaluate(
          (n) => n.isConnected && !!n.closest('.process-window') && !n.hasAttribute('data-expanded'),
        ),
        true,
      );
      assert.equal(
        await entry.locator('.process-frame').isVisible(),
        true,
        'Completed work defaults to an open process',
      );
      const paragraph = await text.locator('p').elementHandle();
      await text.locator('code span').first().waitFor();
      const code = await text.locator('code').elementHandle();
      const outsideStyle = await text
        .locator('p')
        .evaluate((n) => ({ font: getComputedStyle(n).fontSize, color: getComputedStyle(n).color }));
      await entry.getByRole('button', { name: '收起过程', exact: true }).waitFor();
      assert.ok(
        await statusNode.evaluate(
          (n) =>
            n.isConnected && n === document.querySelector('#message-process .message-status') && !n.disabled,
        ),
        'The same component becomes actionable when process content arrives',
      );
      const statusStyle = await status.evaluate((n) => {
        const s = getComputedStyle(n);
        return {
          background: s.backgroundColor,
          borderBottom: s.borderBottomWidth,
          paddingBottom: s.paddingBottom,
        };
      });
      assert.deepEqual(statusStyle, {
        background: 'rgba(0, 0, 0, 0)',
        borderBottom: '1px',
        paddingBottom: '8px',
      });
      await status.focus();
      await status.press('Enter');
      assert.equal(await entry.locator('.process-frame').isHidden(), true, 'Enter toggles once');
      await status.press('Space');
      assert.equal(await entry.locator('.process-frame').isVisible(), true, 'Space toggles once');
      assert.ok(
        await statusNode.evaluate((n) => n === document.activeElement),
        'Keyboard activation preserves focus',
      );
      await paragraph.evaluate(
        (n, { cross, reverse }) => {
          const selection = getSelection();
          const first = cross
            ? document.querySelector('#message-output-entry [data-step="text"] p').firstChild
            : n.firstChild;
          if (reverse) selection.setBaseAndExtent(n.firstChild, n.firstChild.length - 2, first, 2);
          else selection.setBaseAndExtent(first, 2, n.firstChild, n.firstChild.length - 2);
          window.movingTextSelection = {
            anchor: selection.anchorNode,
            anchorOffset: selection.anchorOffset,
            focus: selection.focusNode,
            focusOffset: selection.focusOffset,
            text: selection.toString(),
            cross,
          };
        },
        { cross: viewport.width === 375, reverse: colorScheme === 'dark' },
      );
      message.parts.push(runningTool('one'), runningTool('two'));
      fixture.emit(message);
      const first = entry.locator('[data-part="one"]');
      const second = entry.locator('[data-part="two"]');
      await second.waitFor();
      for (const tool of [first, second])
        assert.equal(await tool.evaluate((n) => !n.closest('.process-window')), true);
      await text.waitFor();
      assert.ok(
        await page.evaluate(() => {
          const selection = getSelection(),
            saved = window.movingTextSelection;
          // A cross-message selection includes changing execution statistics between its boundaries.
          return (
            (saved.cross || selection.toString() === saved.text) &&
            selection.anchorNode === saved.anchor &&
            selection.focusNode === saved.focus &&
            selection.anchorOffset === saved.anchorOffset &&
            selection.focusOffset === saved.focusOffset
          );
        }),
        'Moving completed Text into an open process preserves selection boundaries',
      );
      await page.evaluate(() => getSelection().removeAllRanges());
      const insideStyle = await text
        .locator('p')
        .evaluate((n) => ({ font: getComputedStyle(n).fontSize, color: getComputedStyle(n).color }));
      assert.notDeepEqual(insideStyle, outsideStyle, 'Text changes from body style to process style');
      assert.ok(
        await paragraph.evaluate((n) => n.isConnected && !!n.closest('.process-window')),
        'Moving Text keeps the paragraph',
      );
      assert.ok(await code.evaluate((n) => n.isConnected), 'Moving Text keeps highlighted code');
      await first.locator('.tool-block').click();
      const toolControl = await first.locator('.tool-block').elementHandle();
      message.parts[2] = completedTool('one');
      fixture.emit(message);
      await page.waitForFunction(() =>
        document.querySelector('[data-part="one"]')?.closest('.process-window'),
      );
      assert.equal(
        await second.evaluate((n) => !n.closest('.process-window')),
        true,
        'An unfinished parallel tool stays outside',
      );
      assert.ok(
        await toolControl.evaluate(
          (n) => n.isConnected && n === document.activeElement && n.getAttribute('aria-expanded') === 'true',
        ),
        'Tool expansion survives moving into history',
      );
      message.parts[3] = completedTool('two');
      const answer = textPart('answer', 'The final answer');
      message.parts.push(answer);
      fixture.emit(message);
      const answerNode = await entry.locator('[data-part="answer"] p').elementHandle();
      await entry.locator('[data-part="answer"]').waitFor();
      await entry.getByRole('button', { name: '收起过程', exact: true }).click();
      assert.equal(
        await entry.locator('[data-part="answer"]').evaluate((n) => !n.closest('.process-window')),
        true,
      );
      await answerNode.evaluate((n) => {
        const range = document.createRange();
        range.selectNodeContents(n);
        getSelection().removeAllRanges();
        getSelection().addRange(range);
      });
      message.execution = finish(message);
      fixture.emit(message);
      await entry.locator('.message-result').getByText('Worked', { exact: true }).waitFor();
      assert.equal(
        await entry.locator('.process-frame').isHidden(),
        true,
        'Manual collapse survives completion',
      );
      assert.ok(
        await answerNode.evaluate((n) => n.isConnected && !n.closest('.process-window')),
        'Completion keeps the final answer node outside',
      );
      assert.equal(
        await page.evaluate(() => getSelection().toString()),
        'The final answer',
        'Completion preserves answer selection',
      );
      assert.deepEqual(
        await entry
          .locator('[data-part="answer"] p')
          .evaluate((n) => ({ font: getComputedStyle(n).fontSize, color: getComputedStyle(n).color })),
        outsideStyle,
      );
      await page.screenshot({ path: `../tmp/ui-review/process-${viewport.width}-${colorScheme}.png` });
      assert.equal(
        await entry.locator('[data-part="middle"]').count(),
        0,
        'Collapsed process bodies are unmounted',
      );
      await page.evaluate(() => getSelection().removeAllRanges());

      // A completed Text must stop repairing unfinished Markdown before its message finishes.
      const formatting = makeMessage(
        'formatting',
        'render-session',
        [textPart('formatting-text', '**unfinished')],
        {
          parent_id: message.id,
          execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
        },
      );
      fixture.emit(formatting);
      const formattingRow = page.locator('#message-formatting');
      const formattingText = formattingRow.locator('[data-part="formatting-text"]');
      await formattingText.locator('strong').waitFor();
      const formattingParagraph = await formattingText.locator('p').elementHandle();
      formatting.parts.push(runningTool('formatting-tool'));
      fixture.emit(formatting);
      await formattingRow.getByRole('button', { name: '收起过程', exact: true }).waitFor();
      await formattingText.waitFor();
      assert.equal(
        await formattingText.locator('strong').count(),
        0,
        'Completed Text uses final Markdown while the next tool is still running',
      );
      assert.equal(await formattingText.locator('p').innerText(), '**unfinished');
      assert.ok(await formattingParagraph.evaluate((n) => n.isConnected && !!n.closest('.process-window')));
      formatting.parts[1] = completedTool('formatting-tool');
      formatting.execution = finish(formatting);
      fixture.emit(formatting);

      // Both triggers render exactly the same summary lifecycle and timer.
      const start = new Date();
      await page.clock.install({ time: start });
      await page.clock.setFixedTime(start);
      let parent = formatting.id;
      for (const kind of ['normal', 'compaction']) {
        for (const result of ['finished', 'failed', 'cancelled']) {
          const id = `${kind}-${result}`;
          const summary = {
            id: `${id}-summary`,
            body: { kind: 'summary', progress: { kind: 'running', started_at: start.toISOString() } },
          };
          const compact = makeMessage(id, 'render-session', [summary], {
            parent_id: parent,
            kind,
            role: kind === 'compaction' ? 'system' : 'assistant',
            execution: { kind: 'running', started_at: start.toISOString(), usage: zeroUsage },
          });
          fixture.emit(compact);
          const row = page.locator(`#message-${id}`);
          const block = row.locator('.summary-card');
          await block.waitFor();
          const node = await block.elementHandle();
          assert.equal(await block.evaluate((n) => !n.closest('.process-window')), true);
          await block.getByText('正在压缩', { exact: true }).waitFor();
          assert.equal(
            await block.locator('.disclosure-trigger').isDisabled(),
            true,
            'A running summary without content cannot expand',
          );
          assert.equal(await block.locator('.disclosure-trigger').getAttribute('aria-expanded'), 'false');
          assert.equal(
            await block.locator('.disclosure-trigger').evaluate((n) => getComputedStyle(n).opacity),
            '1',
            'A status-only summary remains readable instead of receiving disabled-button dimming',
          );
          await page.clock.setFixedTime(new Date(start.getTime() + 3000));
          await page.clock.runFor(1000);
          assert.match(await block.locator('.disclosure-trigger').innerText(), /3s/);
          summary.body.progress = {
            kind: result,
            elapsed_seconds: 3,
            ...(result === 'finished'
              ? { text: 'Compacted history', covered_through: 'output-entry' }
              : result === 'failed'
                ? { error: 'fixture failure' }
                : {}),
          };
          if (kind === 'normal' && result === 'finished') {
            fixture.emit(compact);
            await page.waitForFunction(
              (id) => !!document.querySelector(`#message-${id} .summary-card`)?.closest('.process-window'),
              id,
            );
            assert.equal(
              await row.getAttribute('aria-busy'),
              'true',
              'Automatic compaction does not finish the execution',
            );
            assert.equal(
              await block.isVisible(),
              true,
              'Completing a summary keeps the running process open',
            );
            await row.locator('.message-result').getByText('Working', { exact: true }).waitFor();
            compact.parts.push(textPart(`${id}-answer`, 'Answer after automatic compaction'));
            fixture.emit(compact);
            const reply = row.locator(`[data-part="${id}-answer"]`);
            await reply.waitFor();
            assert.equal(
              await reply.evaluate((n) => !n.closest('.process-window')),
              true,
              'The reply after automatic compaction streams outside the completed summary',
            );
          }
          compact.execution = {
            ...finish(compact),
            result:
              result === 'failed'
                ? { kind: 'failed', error: 'fixture failure' }
                : result === 'cancelled'
                  ? { kind: 'cancelled' }
                  : { kind: 'stopped', reason: 'end_turn' },
          };
          fixture.emit(compact);
          await page.waitForFunction(
            (id) => document.querySelector(`#message-${id}`)?.getAttribute('aria-busy') === 'false',
            id,
          );
          if (result === 'finished') {
            assert.equal(
              await node.evaluate((n) => n.isConnected),
              false,
              'Finishing unmounts the folded process',
            );
            assert.equal(
              await block.isHidden(),
              true,
              'The process collapses when the whole Message finishes',
            );
            await row.getByRole('button', { name: '展开过程', exact: true }).click();
            await block.waitFor();
            assert.equal(
              await block.locator('.disclosure-trigger').isEnabled(),
              true,
              'A finished summary enables the same disclosure trigger',
            );
            await block.locator('.disclosure-trigger').click();
            await block.getByText('Compacted history', { exact: true }).waitFor();
          } else {
            assert.ok(
              await node.evaluate((n) => n.isConnected),
              'Failed or cancelled summaries keep their visible block',
            );
            await block.waitFor();
            assert.equal(await block.evaluate((n) => !n.closest('.process-window')), true);
            assert.match(
              await block.innerText(),
              result === 'failed' ? /压缩失败：fixture failure/ : /压缩已取消/,
            );
            assert.equal(
              await block.locator('.disclosure-trigger').isDisabled(),
              true,
              'Failed or cancelled summaries without content stay non-expandable',
            );
          }
          await page.clock.setFixedTime(new Date(start.getTime() + 10000));
          await page.clock.runFor(1000);
          assert.match(await block.locator('.disclosure-trigger').textContent(), /3s/);
          await page.clock.setFixedTime(start);
          parent = id;
        }
      }
      await frames(page);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      assert.deepEqual(errors, []);
      await page.close();
    }
  }
  console.log(
    'Live steps, parallel completion, Text styles, stable nodes, selection and shared compaction lifecycle pass',
  );
} finally {
  await browser.close();
}
