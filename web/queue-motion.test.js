import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { makeBranch, makeMessage, makeSession, mockRpc, textPart, waitForApp } from './test-helpers.js';

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false },
});
const settle = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const finish = (queue) =>
  queue.evaluate((node) => {
    for (const animation of node.getAnimations({ subtree: true })) animation.finish();
  });
const motionCount = (page) => page.evaluate(() => window.queueAnimations.length);
async function fixture(page) {
  const project = {
    id: 'queue-project',
    directory: '/fixture/queue-motion',
    name: 'Queue motion',
    archived: false,
  };
  const session = makeSession('queue-a', project.id, {
    title: 'Queue A',
    active_message_id: 'history',
    queued: 8,
  });
  const other = makeSession('queue-b', project.id, { title: 'Queue B', queued: 1 });
  const pending = (id, order, sessionId = session.id) =>
    makeMessage(id, sessionId, [textPart(`text-${id}`, `Queue input ${id}`)], {
      role: 'user',
      mode: 'followup',
      queue_order: String(order),
      queue: { kind: 'queued' },
      execution: null,
    });
  const entries = new Map(
    Array.from({ length: 8 }, (_, i) => {
      const entry = pending(`q${i}`, i + 1);
      return [entry.id, entry];
    }),
  );
  const otherEntry = pending('other', 1, other.id);
  const history = makeMessage('history', session.id, [
    textPart('history-text', 'Retained answer for a stable selection.'),
  ]);
  const observations = new Map();
  let registration = 0;
  let completeCancel;
  let completePromote;
  let paged = false;
  const emit = (event) => {
    for (const [subscription_id, { socket, scope }] of observations)
      if (scope.kind === 'session' && scope.session_id === session.id)
        socket.send(JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id, event } }));
  };
  await page.addInitScript(() => {
    window.queueAnimations = [];
    // Deliberately retain the native method and call it with each animated element below.
    // oxlint-disable-next-line typescript/unbound-method
    const animate = Element.prototype.animate;
    Element.prototype.animate = function (...args) {
      const animation = animate.apply(this, args);
      if (this.matches('.pending-input'))
        window.queueAnimations.push({ node: this, animation, frames: args[0] });
      return animation;
    };
  });
  await mockRpc(page, async (call, socket) => {
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 16, instance_id: 'queue-motion-fixture' };
      case 'model/list':
        return {
          current: 'fixture/coding',
          choices: [
            { id: 'fixture/coding', name: 'Fixture', provider: 'fixture', current: true, recent: true },
          ],
        };
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        const subscription_id = String(++registration);
        observations.set(subscription_id, { socket, scope });
        return {
          subscription_id,
          snapshot: {
            scope,
            projects: scope.kind === 'projects' ? [project] : [],
            sessions: scope.kind === 'projects' ? [] : [session, other],
            messages:
              scope.kind !== 'session'
                ? []
                : scope.session_id === session.id
                  ? [history, ...entries.values()]
                  : [otherEntry],
            branches:
              scope.kind === 'session'
                ? [makeBranch(scope.session_id, scope.session_id === session.id ? history.id : null)]
                : [],
            queue_next: scope.kind === 'session' && scope.session_id === session.id && !paged ? '8' : null,
          },
        };
      }
      case 'subscription/unsubscribe':
        observations.delete(call.params.subscription_id);
        return null;
      case 'session/queue': {
        const entry = pending('page', 9);
        entries.set(entry.id, entry);
        paged = true;
        socket.send(
          JSON.stringify({
            jsonrpc: '2.0',
            method: 'page',
            params: {
              subscription_id: call.params.subscription_id,
              request_id: call.params.request_id,
              page: {
                kind: 'queue',
                range_id: 'queue-more',
                branch_id: session.selected_branch_id,
                after: call.params.after,
                messages: [entry],
                next: null,
              },
            },
          }),
        );
        return null;
      }
      case 'session/withdraw':
        await new Promise((resolve) => {
          completeCancel = resolve;
        });
        entries.set(call.params.message_id, {
          ...entries.get(call.params.message_id),
          queue: { kind: 'withdrawn', at: new Date().toISOString() },
        });
        emit({
          kind: 'message_baseline',
          range_id: 'queue-live',
          message: entries.get(call.params.message_id),
        });
        return null;
      case 'session/promote':
        await new Promise((resolve) => {
          completePromote = resolve;
        });
        entries.set(call.params.message_id, { ...entries.get(call.params.message_id), mode: 'steer' });
        emit({
          kind: 'message_baseline',
          range_id: 'queue-live',
          message: entries.get(call.params.message_id),
        });
        return {};
      default:
        throw new Error(`Unexpected queue motion RPC: ${call.method}`);
    }
  });
  return {
    session,
    add(id, order) {
      const entry = pending(id, order);
      entries.set(id, entry);
      emit({ kind: 'message_baseline', range_id: 'queue-live', message: entry });
    },
    start(id) {
      const entry = {
        ...entries.get(id),
        parent_id: history.id,
        queue: { kind: 'claimed', by: 'next' },
      };
      entries.set(id, entry);
      emit({ kind: 'message_baseline', range_id: 'queue-live', message: entry });
      emit({ kind: 'branch', branch: makeBranch(session.id, id) });
    },
    cancel() {
      assert.ok(completeCancel);
      completeCancel();
    },
    promote() {
      assert.ok(completePromote);
      completePromote();
    },
  };
}
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const width of [1440, 375])
    for (const colorScheme of ['light', 'dark'])
      for (const reduced of [false, true]) {
        const page = await browser.newPage({
          viewport: { width, height: 960 },
          colorScheme,
          reducedMotion: reduced ? 'reduce' : 'no-preference',
        });
        const errors = [];
        page.on('pageerror', (error) => errors.push(error.message));
        try {
          const data = await fixture(page);
          await page.goto(`${server.resolvedUrls.local[0]}sessions/${data.session.id}`);
          await waitForApp(page);
          const queue = page.locator('.pending-list-items');
          const row = (id) => queue.locator(`[data-pending-entry="${id}"]`);
          await row('q7').waitFor();
          await settle(page);
          assert.equal(await motionCount(page), 0, 'Initial snapshots never animate the queue');
          await page.evaluate(() => document.documentElement.style.setProperty('--motion-normal', '2s'));
          const retained = await row('q3').elementHandle();
          const input = page.locator('#message-input');
          await input.fill('Draft kept while the queue changes');
          await input.evaluate((node) => node.setSelectionRange(5, 9));
          const originalInput = await input.elementHandle();
          const answer = page.locator('[data-part="history-text"] p');
          const originalAnswer = await answer.elementHandle();
          await answer.evaluate((node) => {
            window.getSelection().selectAllChildren(node);
            const selection = window.getSelection();
            window.queueSelection = {
              anchor: selection.anchorNode,
              focus: selection.focusNode,
              start: selection.anchorOffset,
              end: selection.focusOffset,
              text: selection.toString(),
            };
          });
          await page.locator('.pending-list').evaluate((node) => {
            node.scrollTop = 30;
            window.queueScrollTop = node.scrollTop;
          });
          const inputBefore = await originalInput.evaluate((node) => ({
            value: node.value,
            start: node.selectionStart,
            end: node.selectionEnd,
          }));
          data.add('new', 10);
          await row('new').waitFor();
          await settle(page);
          assert.equal(await motionCount(page), reduced ? 0 : 1, 'Only a genuinely new input fades in');
          if (!reduced) {
            const frame = await row('new').evaluate((node) => {
              const animation = node.getAnimations()[0];
              animation.pause();
              animation.currentTime = Number(animation.effect.getTiming().duration) / 2;
              return {
                frames: animation.effect.getKeyframes(),
                opacity: Number(getComputedStyle(node).opacity),
              };
            });
            assert.equal(frame.frames[0].opacity, '0');
            assert.ok(frame.opacity > 0 && frame.opacity < 1, 'The entrance has a real intermediate frame');
          }
          assert.ok(await retained.evaluate((node) => node.isConnected));
          assert.deepEqual(
            await originalInput.evaluate((node) => ({
              connected: node.isConnected && node === document.querySelector('#message-input'),
              value: node.value,
              start: node.selectionStart,
              end: node.selectionEnd,
            })),
            { connected: true, ...inputBefore },
          );
          assert.ok(await originalAnswer.evaluate((node) => node.isConnected));
          assert.ok(
            await page.evaluate(() => {
              const current = window.getSelection(),
                saved = window.queueSelection;
              return (
                current.anchorNode === saved.anchor &&
                current.focusNode === saved.focus &&
                current.anchorOffset === saved.start &&
                current.focusOffset === saved.end &&
                current.toString() === saved.text &&
                document.querySelector('.pending-list').scrollTop === window.queueScrollTop
              );
            }),
            'Unrelated text selection and queue scroll are untouched',
          );
          await finish(queue);
          await page.evaluate(() => window.getSelection().removeAllRanges());
          await input.focus();
          await input.evaluate((node) => node.setSelectionRange(5, 9));
          data.add('focused', 15);
          await row('focused').waitFor();
          await settle(page);
          assert.ok(
            await originalInput.evaluate(
              (node) =>
                node === document.activeElement &&
                node.isConnected &&
                node.value === 'Draft kept while the queue changes' &&
                node.selectionStart === 5 &&
                node.selectionEnd === 9,
            ),
            'Queue updates retain the focused draft and its caret range',
          );
          await finish(queue);
          const beforePage = await motionCount(page);
          await page.getByRole('button', { name: '更多待执行消息', exact: true }).click();
          await row('page').waitFor();
          await settle(page);
          assert.equal(await motionCount(page), beforePage, 'Queue pagination installs a silent baseline');
          const beforeProgress = await motionCount(page);
          await row('q0').getByRole('button', { name: '补充当前任务', exact: true }).click();
          await row('q0').getByRole('button', { name: '提交中…', exact: true }).waitFor();
          await settle(page);
          assert.equal(await motionCount(page), beforeProgress, 'Progress text does not replay row motion');
          data.promote();
          await row('q0')
            .getByRole('button', { name: '提交中…', exact: true })
            .waitFor({ state: 'detached' });
          await settle(page);
          assert.equal(await motionCount(page), beforeProgress, 'Mode changes do not replay queue motion');
          const removed = await row('q1').elementHandle();
          await row('q1').getByRole('button', { name: '取消待执行消息', exact: true }).click();
          await row('q1').getByRole('button', { name: '取消待执行消息', exact: true }).waitFor();
          await page.waitForFunction(
            () => document.querySelector('[data-pending-entry="q1"]')?.getAttribute('aria-busy') === 'true',
          );
          assert.equal(
            await motionCount(page),
            beforeProgress,
            'Cancellation progress is not a structural update',
          );
          data.cancel();
          await row('q1').waitFor({ state: 'detached' });
          await settle(page);
          assert.ok(
            await removed.evaluate((node) => !node.isConnected && node.getAnimations().length === 0),
            'Cancelled inputs have no retained interactive ghost',
          );
          const flip = await row('q3').evaluate((node) => {
            const animation = node.getAnimations()[0];
            if (!animation) return null;
            animation.pause();
            animation.currentTime = Number(animation.effect.getTiming().duration) / 2;
            return { frames: animation.effect.getKeyframes(), transform: getComputedStyle(node).transform };
          });
          if (reduced) assert.equal(flip, null);
          else {
            assert.ok(flip.frames[0].transform.startsWith('translate('));
            assert.notEqual(flip.transform, 'none', 'Surviving rows have a real intermediate FLIP frame');
          }
          assert.ok(
            await retained.evaluate(
              (node) => node.isConnected && node === document.querySelector('[data-pending-entry="q3"]'),
            ),
          );
          // A second structural update cancels the previous effects instead of stacking them.
          data.start('q2');
          await row('q2').waitFor({ state: 'detached' });
          await page.locator('#message-q2 .user-step, #message-q2.user-step').waitFor();
          await settle(page);
          assert.equal(
            await page.getByText('Queue input q2', { exact: true }).count(),
            1,
            'Dequeued user content is rendered once, not cloned for an exit',
          );
          assert.equal(
            await retained.evaluate((node) => node.getAnimations().length),
            reduced ? 0 : 1,
            'Rapid changes replace owned effects',
          );
          await finish(queue);
          // Queue-local selection suppresses movement while retaining the exact text node.
          await row('q3')
            .locator('.pending-text')
            .evaluate((node) => {
              window.getSelection().selectAllChildren(node);
            });
          const beforeSelection = await motionCount(page);
          data.add('selected', 11);
          await row('selected').waitFor();
          await settle(page);
          assert.equal(await motionCount(page), beforeSelection);
          assert.equal(await page.evaluate(() => window.getSelection().toString()), 'Queue input q3');
          await page.evaluate(() => window.getSelection().removeAllRanges());
          // hidden/unhidden remains immediate and does not replay the list.
          await page.getByRole('button', { name: '收起待执行消息', exact: true }).click();
          data.add('hidden', 12);
          await row('hidden').waitFor({ state: 'attached' });
          await settle(page);
          assert.equal(await motionCount(page), beforeSelection);
          await page.getByRole('button', { name: '展开待执行消息', exact: true }).click();
          await settle(page);
          assert.equal(await motionCount(page), beforeSelection);
          data.add('cleanup', 13);
          await row('cleanup').waitFor();
          await settle(page);
          const active = await row('cleanup').evaluateHandle((node) => node.getAnimations()[0]);
          // Navigate through the real router (mobile sidebar need not be opened for programmatic click).
          await page
            .locator('[data-sidebar-projects] .session-row[data-session="queue-b"]')
            .evaluate((node) => node.click());
          await row('other').waitFor();
          await settle(page);
          assert.equal(
            await active.evaluate((animation) => animation?.playState ?? 'idle'),
            'idle',
            'Session changes cancel old queue effects',
          );
          assert.equal(
            await row('other').evaluate((node) => node.getAnimations().length),
            0,
            'Switching sessions never batch-animates its queue',
          );
          await page
            .locator('[data-sidebar-projects] .session-row[data-session="queue-a"]')
            .evaluate((node) => node.click());
          await row('cleanup').waitFor();
          await settle(page);
          assert.equal(await queue.evaluate((node) => node.getAnimations({ subtree: true }).length), 0);
          if (!reduced) {
            for (const [index, event] of [
              'wheel',
              'pointerdown',
              'touchstart',
              'selectionchange',
            ].entries()) {
              const id = `gesture-${event}`;
              data.add(id, 20 + index);
              await row(id).waitFor();
              await settle(page);
              assert.ok(await row(id).evaluate((node) => node.getAnimations().length > 0));
              if (event === 'selectionchange') {
                await row('q3')
                  .locator('.pending-text')
                  .evaluate((node) => window.getSelection().selectAllChildren(node));
              } else {
                await queue.evaluate(
                  (node, type) => node.dispatchEvent(new Event(type, { bubbles: true })),
                  event,
                );
              }
              await page.waitForFunction(
                (id) => !document.querySelector(`[data-pending-entry="${id}"]`).getAnimations().length,
                id,
              );
              await page.evaluate(() => window.getSelection().removeAllRanges());
            }
            data.add('preference', 30);
            await row('preference').waitFor();
            await settle(page);
            assert.ok(await row('preference').evaluate((node) => node.getAnimations().length > 0));
            await page.emulateMedia({ reducedMotion: 'reduce' });
            await page.waitForFunction(
              () => !document.querySelector('[data-pending-entry="preference"]').getAnimations().length,
            );
          }
          assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
          assert.deepEqual(errors, []);
        } finally {
          await page.close();
        }
      }
  console.log(
    'queue motion: additions, FLIP, silent baselines, continuity, reduced motion and cleanup passed',
  );
} finally {
  await browser?.close();
  await server.close();
}
