import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  conversationItem,
  conversationTurn,
  messageItem,
  mockTurnConversation,
  waitForApp,
} from './test-helpers.js';
import { notify } from './test-fixtures/rpc.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const sessionId = 'render-session';
const thought = (turn, id, position, text) =>
  conversationItem(turn, id, position, { kind: 'reasoning', text, elapsed_seconds: 0, finished: true });
const cursor = (item) => ({ turn_id: item.turn_id, item_id: item.id, position: item.position });
const failures = [];
try {
  for (const width of [1440, 375]) {
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({ viewport: { width, height: 960 }, colorScheme });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      const ids = [
        'empty-process',
        'empty-with-receipt',
        'empty-summary-0',
        'empty-summary-1',
        'truncated-summary',
        'paged-process',
        'live-empty-process',
      ];
      const turns = ids.map((id, index) =>
        conversationTurn(id, {
          parent: index ? { kind: 'end_of_turn', turn_id: ids[index - 1] } : null,
          running: id === 'live-empty-process',
        }),
      );
      const submission = {
        original_branch_id: `${sessionId}-branch`,
        original_mode: 'steer',
        queue_order: '2',
        created_at: turns[0].created_at,
      };
      const items = [
        thought(ids[0], 'empty-thought', 0, ''),
        thought(ids[0], 'blank-thought', 1, ' \n\u2003'),
        messageItem(ids[0], 'blank-text', 2, ' \n'),
        messageItem(ids[0], 'empty-answer', 3, 'Answer without a visible process'),
        thought(ids[1], 'receipt-blank-thought', 0, ' '),
        messageItem(ids[1], 'input-entry', 1, '检查渲染效果', { source: { kind: 'user' }, submission }),
        messageItem(ids[1], 'receipt-answer', 2, 'Answer after received input'),
        ...[0, 1].flatMap((index) => [
          conversationItem(ids[index + 2], `blank-summary-${index}`, 0, {
            kind: 'summary',
            phase: 'finished',
            text: index ? ' \n\u2003' : '',
          }),
          messageItem(ids[index + 2], `summary-answer-${index}`, 1, 'Answer after summary'),
        ]),
        conversationItem(ids[4], 'truncated-summary-item', 0, {
          kind: 'summary',
          phase: 'finished',
          text: ' '.repeat(512),
        }),
        messageItem(ids[4], 'truncated-summary-answer', 1, 'Answer after truncated summary'),
        ...Array.from({ length: 61 }, (_, index) =>
          thought(
            ids[5],
            index ? `paged-thought-${index}` : 'earlier-thought',
            index,
            index ? `Visible thought ${index}` : 'Visible thought on an earlier page',
          ),
        ),
        messageItem(ids[5], 'paged-answer', 61, 'Answer after a partially loaded process'),
        messageItem(ids[6], 'live-blank-text', 0, ' ', {}, 'temporary'),
        messageItem(ids[6], 'live-answer', 1, '', {}, 'temporary'),
      ];
      let pageSerial = 0;
      const fixture = await mockTurnConversation(page, {
        turns,
        items,
        details: [
          {
            ...items.find((item) => item.id === 'truncated-summary-item'),
            body: {
              kind: 'summary',
              progress: {
                kind: 'finished',
                text: `${' '.repeat(512)}Nonblank detail`,
                elapsed_seconds: 0,
                covered: { kind: 'end_of_turn', turn_id: ids[3] },
              },
            },
          },
        ],
        handle(call, socket) {
          if (call.method === 'session/timeline' && [ids[0], ids[1], ids[6]].includes(call.params.turn_id)) {
            const values = items.filter(
              (item) =>
                item.turn_id === call.params.turn_id &&
                item.body.kind === 'message' &&
                item.body.content.some((part) => part.text?.trim()),
            );
            notify(socket, 'page', {
              subscription_id: call.params.subscription_id,
              request_id: call.params.request_id,
              page: {
                kind: 'timeline',
                page: {
                  range: {
                    range_id: `visible-${++pageSerial}`,
                    session_id: sessionId,
                    turn_id: call.params.turn_id,
                    start: values[0]?.position ?? 0,
                    end: (values.at(-1)?.position ?? -1) + 1,
                    before: null,
                    after: null,
                  },
                  rows: values.map((item) => ({ kind: 'item', item })),
                },
              },
            });
            return null;
          }
          if (call.method === 'session/groupItems' && call.params.turn_id === ids[5]) {
            const all = items.filter((item) => item.turn_id === ids[5] && item.body.kind === 'reasoning');
            const end =
              call.params.position.kind === 'before' ? call.params.position.cursor.position : all.length;
            const values = all.slice(Math.max(0, end - 50), end);
            notify(socket, 'page', {
              subscription_id: call.params.subscription_id,
              request_id: call.params.request_id,
              page: {
                kind: 'items',
                page: {
                  range: {
                    range_id: `members-${++pageSerial}`,
                    session_id: sessionId,
                    turn_id: ids[5],
                    start: values[0].position,
                    end: values.at(-1).position + 1,
                    before: values[0].position ? cursor(values[0]) : null,
                    after: null,
                  },
                  items: values,
                },
              },
            });
            return null;
          }
        },
      });
      await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
      await waitForApp(page);
      const entry = (id) => page.locator(`[data-turn="${id}"]`);
      const open = (node) => node.getByRole('button', { name: '展开执行过程', exact: true }).click();
      const empty = entry(ids[0]);
      await open(empty);
      await empty.locator('.message-status:not(.message-status-toggle)').waitFor();
      assert.equal(await empty.locator('.message-status').isDisabled(), true);
      assert.equal(await empty.locator('[data-process-group]').count(), 0);
      assert.equal(
        await empty.locator('[data-item="empty-thought"], [data-item="blank-thought"]').count(),
        0,
      );
      await empty.getByText('Answer without a visible process', { exact: true }).waitFor();
      const receipt = entry(ids[1]);
      await open(receipt);
      await receipt.locator('[data-item="input-entry"]').waitFor();
      assert.match(await receipt.locator('[data-item="input-entry"]').innerText(), /检查渲染效果/);
      assert.equal(await receipt.locator('[data-item="receipt-blank-thought"]').count(), 0);
      for (const index of [0, 1]) {
        const node = entry(ids[index + 2]);
        await open(node);
        await node.getByRole('button', { name: '展开过程分组', exact: true }).click();
        const trigger = node.locator(`[data-item="blank-summary-${index}"] .disclosure-trigger`);
        await trigger.waitFor();
        try {
          assert.equal(await trigger.isDisabled(), true, 'Blank summaries cannot be expanded');
          await trigger.evaluate((element) => element.click());
          assert.equal(await trigger.getAttribute('aria-expanded'), 'false');
          assert.equal(
            await node.locator(`[data-item="blank-summary-${index}"] .disclosure-content`).count(),
            0,
          );
        } catch (error) {
          failures.push(`${width}/${colorScheme}/summary-${index}: ${error.message}`);
        }
      }
      const truncated = entry(ids[4]);
      await open(truncated);
      await truncated.getByRole('button', { name: '展开过程分组', exact: true }).click();
      const truncatedTrigger = truncated.locator('[data-item="truncated-summary-item"] .disclosure-trigger');
      assert.equal(await truncatedTrigger.isDisabled(), false, 'A full-length blank preview may hide detail');
      await truncatedTrigger.click();
      await truncated.getByText('Nonblank detail', { exact: true }).waitFor();
      const paged = entry(ids[5]);
      await open(paged);
      await paged.getByRole('button', { name: '展开过程分组', exact: true }).click();
      const viewport = paged.locator('.process-window');
      await viewport.locator('[data-item="paged-thought-60"]').waitFor();
      await viewport.hover();
      await page.mouse.wheel(0, -100000);
      for (
        let attempt = 0;
        attempt < 20 && !(await viewport.locator('[data-item="earlier-thought"]').isVisible());
        attempt++
      ) {
        await viewport.hover();
        await page.mouse.wheel(0, -10000);
        await frames(page);
      }
      await viewport.locator('[data-item="earlier-thought"]').waitFor();
      assert.equal(await paged.locator('.message-status').isDisabled(), false);
      await viewport.locator('[data-item="earlier-thought"] .disclosure-trigger').click();
      await viewport.getByText('Visible thought on an earlier page', { exact: true }).waitFor();
      const live = entry(ids[6]);
      await live.locator('.message-status:not(.message-status-toggle)').waitFor();
      assert.equal(await live.locator('[data-process-group]').count(), 0);
      const reads = () =>
        fixture.sockets.calls.filter(
          (call) => call.method === 'session/timeline' && call.params.turn_id === ids[6],
        ).length;
      const before = reads();
      assert.equal(before, 1, 'Live timeline loads once before it is known to be empty');
      const old = items.find((item) => item.id === 'live-blank-text');
      const updated = messageItem(
        ids[6],
        old.id,
        old.position,
        ' Text arriving after an empty chunk',
        {},
        'temporary',
      );
      items[items.indexOf(old)] = updated;
      fixture.event({
        kind: 'item_update',
        update: { session_id: sessionId, turn_id: ids[6], item: updated },
      });
      fixture.event({ kind: 'timeline_changed', session_id: sessionId, turn_id: ids[6] });
      await live.locator('[data-item="live-blank-text"]').waitFor();
      assert.equal(await live.locator('.message-status').isDisabled(), false);
      await frames(page);
      assert.equal(reads(), before + 1, 'A timeline membership change refreshes the existing directory once');
      assert.deepEqual(errors, []);
      await page.close();
    }
  }
  assert.deepEqual(failures, [], `Blank-summary regression:\n${failures.join('\n')}`);
  console.log(
    'Empty processes, blank summaries, direct inputs, paged groups and live empty-to-text updates passed',
  );
} finally {
  await browser.close();
}
