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
const markdown =
  'Working on the change\n\n```js\nconst value = 1;\n```\n\nSecond paragraph with **emphasis**.';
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
const finish = (message, result = { kind: 'stopped', reason: 'end_turn' }) => ({
  ...message.execution,
  kind: 'finished',
  finished_at: new Date().toISOString(),
  result,
});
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
      code: style(root.querySelector('.markdown .code-block')),
      card: style(root.querySelector('.markdown .code-card')),
      codeHeading: style(root.querySelector('.markdown .code-heading')),
    };
  });
}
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
      assert.equal(await entry.locator('.transcript-current').count(), 0, 'The split region is gone');
      assert.equal(
        await entry
          .locator('.thought-block')
          .evaluate(
            (node) =>
              !node.closest('.conversation-step').hasAttribute('data-process') &&
              node.closest('.conversation-step').hasAttribute('data-retained') &&
              node.closest('.conversation-step').parentElement ===
                document.querySelector('#message-process .process-window'),
          ),
        true,
        'Live work is retained inside the single timeline',
      );
      const status = entry.locator('.message-status');
      const statusNode = await status.elementHandle();
      assert.equal(await status.evaluate((node) => node.tagName), 'BUTTON');
      assert.equal(await status.isDisabled(), true, 'A status without process content is not actionable');
      assert.equal(
        await status.evaluate((node) => getComputedStyle(node).opacity),
        '1',
        'Status-only execution remains readable',
      );
      const middle = textPart('middle', markdown);
      thought.body.finished = true;
      message.parts.push(middle);
      fixture.emit(message);
      const text = entry.locator('[data-part="middle"]');
      await text.waitFor();
      const code = await text.locator('code').elementHandle();
      const retainedStyle = await styleFingerprint(text);
      assert.equal(
        await thoughtNode.evaluate(
          (node) =>
            node.isConnected &&
            node.closest('.conversation-step').hasAttribute('data-process') &&
            node.closest('.conversation-step').parentElement ===
              document.querySelector('#message-process .process-window'),
        ),
        true,
        'Completing work folds the same Step in place',
      );
      assert.equal(
        await text.evaluate((node) => node.closest('.conversation-step').hasAttribute('data-retained')),
        true,
      );
      assert.equal(
        await statusNode.evaluate(
          (node) =>
            node.isConnected &&
            node === document.querySelector('#message-process .message-status') &&
            !node.disabled,
        ),
        true,
        'The same status component becomes actionable',
      );
      assert.equal(await status.getAttribute('aria-expanded'), 'true');
      const statusStyle = await status.evaluate((node) => {
        const style = getComputedStyle(node);
        return {
          background: style.backgroundColor,
          borderBottom: style.borderBottomWidth,
          paddingBottom: style.paddingBottom,
        };
      });
      assert.deepEqual(statusStyle, {
        background: 'rgba(0, 0, 0, 0)',
        borderBottom: '1px',
        paddingBottom: '8px',
      });

      await status.focus();
      await status.press('Enter');
      await page.waitForFunction(
        () => document.querySelector('#message-process .process-frame')?.dataset.collapsed === 'true',
      );
      assert.equal(
        await thoughtNode.evaluate((node) => node.closest('.conversation-step').hidden),
        true,
        'Enter hides only the completed prefix',
      );
      assert.equal(await text.isVisible(), true, 'Folding retains current Text in the same timeline');
      assert.ok(
        await thoughtNode.evaluate((node) => node.isConnected),
        'A folded running prefix stays loaded',
      );
      await status.press('Space');
      assert.equal(
        await thoughtNode.evaluate((node) => node.closest('.conversation-step').hidden),
        false,
        'Space restores the process prefix',
      );
      assert.ok(
        await statusNode.evaluate((node) => node === document.activeElement),
        'Keyboard activation preserves focus',
      );

      message.parts.push(runningTool('one'), runningTool('two'));
      fixture.emit(message);
      const first = entry.locator('[data-part="one"]');
      const second = entry.locator('[data-part="two"]');
      await second.waitFor();
      for (const tool of [first, second])
        assert.equal(
          await tool.evaluate(
            (node) =>
              node.closest('.conversation-step').hasAttribute('data-retained') &&
              !node.closest('.conversation-step').hidden,
          ),
          true,
          'Parallel active tools stay retained inside the timeline',
        );
      await text.waitFor();
      assert.ok(
        await text.evaluate(
          (node) =>
            node.closest('.conversation-step').hasAttribute('data-process') &&
            !node.closest('.conversation-step').hidden &&
            node.closest('.conversation-step').parentElement ===
              document.querySelector('#message-process .process-window'),
        ),
        'Completing Text keeps the original Step in the one timeline',
      );
      assert.deepEqual(
        await styleFingerprint(text),
        retainedStyle,
        'data-process does not change Text typography',
      );
      assert.ok(await code.evaluate((node) => node.isConnected), 'Folding keeps highlighted code');

      await first.locator('.tool-block').click();
      const toolControl = await first.locator('.tool-block').elementHandle();
      message.parts[message.parts.findIndex((part) => part.id === 'one')] = completedTool('one');
      fixture.emit(message);
      await frames(page);
      assert.equal(
        await first.evaluate(
          (node) =>
            node.closest('.conversation-step').hasAttribute('data-process') &&
            !node.closest('.conversation-step').hasAttribute('data-retained') &&
            !node.closest('.conversation-step').hidden,
        ),
        true,
        'Expanded focused process work does not inflate the mandatory retained span',
      );
      assert.ok(
        await toolControl.evaluate(
          (node) => node.isConnected && node.getAttribute('aria-expanded') === 'true',
        ),
        'Tool expansion survives the update',
      );
      assert.ok(
        await toolControl.evaluate((node) => node === document.activeElement),
        'Focused tool keeps focus while its process classification updates',
      );
      await toolControl.evaluate((node) => node.blur());
      await status.focus();
      await status.press('Enter');
      await status.press('Space');
      await page.waitForFunction(() =>
        document
          .querySelector('#message-process [data-part="one"]')
          ?.closest('.conversation-step')
          .hasAttribute('data-process'),
      );
      assert.equal(
        await second.evaluate(
          (node) =>
            node.closest('.conversation-step').hasAttribute('data-retained') &&
            !node.closest('.conversation-step').hidden,
        ),
        true,
        'An unfinished parallel tool stays protected outside the folded prefix',
      );

      message.parts[message.parts.findIndex((part) => part.id === 'two')] = completedTool('two');
      const answer = textPart('answer', markdown);
      message.parts.push(answer);
      fixture.emit(message);
      const answerNode = await entry.locator('[data-part="answer"]').elementHandle();
      const answerParagraph = await entry.locator('[data-part="answer"] p').first().elementHandle();
      await entry.locator('[data-part="answer"]').waitFor();
      assert.deepEqual(
        await styleFingerprint(entry.locator('[data-part="middle"]')),
        await styleFingerprint(entry.locator('[data-part="answer"]')),
        'Process Text and current Text compute identical body and code styles',
      );
      await entry.getByRole('button', { name: '收起过程', exact: true }).click();
      assert.equal(
        await entry
          .locator('[data-part="middle"]')
          .evaluate(
            (node) =>
              node.closest('.conversation-step').hidden &&
              node.closest('.conversation-step').parentElement ===
                document.querySelector('#message-process .process-window'),
          ),
        true,
        'Manual folding hides but retains loaded process Steps',
      );
      assert.equal(await entry.locator('[data-part="answer"]').isVisible(), true);

      const answerHeight = await answerNode.evaluate((node) => node.getBoundingClientRect().height);
      const answerParent = await answerNode.evaluateHandle((node) => node.parentElement);
      const answerSelection = await answerParagraph.evaluate((node) => node.textContent);
      await answerParagraph.evaluate((node) => {
        const range = document.createRange();
        range.selectNodeContents(node);
        getSelection().removeAllRanges();
        getSelection().addRange(range);
      });
      message.execution = finish(message);
      fixture.emit(message);
      await entry.locator('.message-result').getByText('Worked', { exact: true }).waitFor();
      assert.equal(
        await entry.locator('[data-part="middle"]').count(),
        0,
        'Historical completion releases the folded prefix',
      );
      assert.ok(
        await answerNode.evaluate(
          (node, { height }) =>
            node.isConnected && Math.abs(node.getBoundingClientRect().height - height) <= 1,
          { height: answerHeight },
        ),
        'Completion keeps the answer height',
      );
      assert.ok(
        await answerNode.evaluate((node, parent) => node.parentElement === parent, answerParent),
        'Completion keeps the answer part parent',
      );
      assert.ok(
        await answerNode.evaluate(
          (node) =>
            node.closest('.conversation-step')?.parentElement ===
            document.querySelector('#message-process .process-window'),
        ),
        'Completion keeps the answer Step parent',
      );
      assert.equal(
        await page.evaluate(() => getSelection().toString()),
        answerSelection,
        'Completion preserves the answer selection',
      );
      await page.evaluate(() => getSelection().removeAllRanges());
      await page.screenshot({ path: `../tmp/ui-review/process-${viewport.width}-${colorScheme}.png` });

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
      await page.waitForFunction(() =>
        document
          .querySelector('#message-formatting [data-part="formatting-text"]')
          ?.closest('.conversation-step')
          .hasAttribute('data-process'),
      );
      assert.equal(
        await formattingText.locator('strong').count(),
        0,
        'Completed Text uses final Markdown while the next tool is still running',
      );
      assert.equal(await formattingText.locator('p').innerText(), '**unfinished');
      assert.ok(
        await formattingParagraph.evaluate(
          (node) =>
            node.isConnected &&
            node.closest('.conversation-step')?.parentElement ===
              document.querySelector('#message-formatting .process-window'),
        ),
        'Finished Markdown keeps its paragraph in the timeline',
      );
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
          assert.equal(
            await block.evaluate(
              (element) =>
                element.closest('.conversation-step').hasAttribute('data-retained') &&
                element.closest('.conversation-step').parentElement === element.closest('.process-window'),
            ),
            true,
            'A running summary is retained in the one timeline',
          );
          await block.getByText('正在压缩', { exact: true }).waitFor();
          assert.equal(
            await block.locator('.disclosure-trigger').isDisabled(),
            true,
            'A running summary without content cannot expand',
          );
          assert.equal(await block.locator('.disclosure-trigger').getAttribute('aria-expanded'), 'false');
          assert.equal(
            await block
              .locator('.disclosure-trigger')
              .evaluate((element) => getComputedStyle(element).opacity),
            '1',
            'A status-only summary remains readable',
          );
          await page.clock.setFixedTime(new Date(start.getTime() + 3000));
          await page.clock.runFor(1000);
          assert.match(await block.locator('.disclosure-trigger').textContent(), /3s/);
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
              (messageId) =>
                document
                  .querySelector(`#message-${messageId} .summary-card`)
                  ?.closest('.conversation-step')
                  .hasAttribute('data-process'),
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
              'Completing a summary keeps the running process visible',
            );
            await row.locator('.message-result').getByText('Working', { exact: true }).waitFor();
            compact.parts.push(textPart(`${id}-answer`, 'Answer after automatic compaction'));
            fixture.emit(compact);
            const reply = row.locator(`[data-part="${id}-answer"]`);
            await reply.waitFor();
            assert.equal(
              await reply.evaluate(
                (element) =>
                  element.closest('.conversation-step').hasAttribute('data-retained') &&
                  element.closest('.conversation-step').parentElement === element.closest('.process-window'),
              ),
              true,
              'The reply after automatic compaction stays retained in the timeline',
            );
          }
          compact.execution = finish(
            compact,
            result === 'failed'
              ? { kind: 'failed', error: 'fixture failure' }
              : result === 'cancelled'
                ? { kind: 'cancelled' }
                : { kind: 'stopped', reason: 'end_turn' },
          );
          fixture.emit(compact);
          await page.waitForFunction(
            (messageId) =>
              document.querySelector(`#message-${messageId}`)?.getAttribute('aria-busy') === 'false',
            id,
          );
          if (result === 'finished') {
            assert.equal(
              await node.evaluate((element) => element.isConnected),
              false,
              'Finishing disposes the folded summary prefix',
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
              await node.evaluate((element) => element.isConnected),
              'Failed or cancelled summaries keep their visible block',
            );
            await block.waitFor();
            assert.equal(
              await block.evaluate(
                (element) =>
                  element.closest('.conversation-step').hasAttribute('data-retained') &&
                  !element.closest('.conversation-step').hidden,
              ),
              true,
              'Failed or cancelled summaries stay retained after completion',
            );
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
    'Live Steps, prefix-only folding, parallel completion, Text styles, stable nodes, selection and compaction lifecycle pass',
  );
} finally {
  await browser.close();
}
