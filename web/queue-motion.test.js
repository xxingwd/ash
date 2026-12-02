import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { makeTurnSession, mockTurnRpc, turnFixture, waitForApp, zeroUsage } from './test-helpers.js';
import { fixtureMetadata, setFixtureBranch, notifyChange } from './test-fixtures/rpc.js';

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
  const session = makeTurnSession('queue-a', project.id, {
    title: 'Queue A',
    active_turn_id: 'queue-a-turn',
    queued: 8,
  });
  const other = makeTurnSession('queue-b', project.id, { title: 'Queue B', queued: 1 });
  const pending = (id, order, owner = session) => ({
    item: {
      id,
      turn_id: `turn-${id}`,
      position: 0,
      durability: 'confirmed',
      body: {
        kind: 'message',
        source: { kind: 'user' },
        content: [{ kind: 'text', text: `Queue input ${id}`, truncated: false }],
        submission: {
          original_branch_id: owner.selected_branch_id,
          original_mode: 'followup',
          queue_order: String(order),
          created_at: owner.created_at,
        },
        reply_to: null,
        has_detail: false,
      },
    },
    turn: {
      id: `turn-${id}`,
      session_id: owner.id,
      branch_id: owner.selected_branch_id,
      created_at: owner.created_at,
      state: { kind: 'pending', first_item: id },
      has_output: false,
    },
  });
  const entries = new Map(Array.from({ length: 8 }, (_, i) => [`q${i}`, pending(`q${i}`, i + 1)]));
  const claimedHistory = [];
  const otherEntry = pending('other', 1, other);
  const observations = new Map();
  let completeCancel;
  let completePromote;
  let paged = false;
  const emit = (event) => {
    for (const [scopeKey, { socket, scope }] of observations)
      if (scope.kind === 'session' && scope.session_id === session.id) notifyChange(socket, scopeKey, event);
  };
  const snapshot = (scope) => {
    const isSource = scope.kind === 'session' && scope.session_id === session.id;
    const value = turnFixture(
      scope,
      [project],
      [session, other],
      isSource ? 'Retained answer for a stable selection.' : undefined,
    );
    if (scope.kind === 'session') {
      const history = value.history?.turns[0];
      if (history) {
        history.state = {
          kind: 'running',
          execution: 'conversation',
          parent: null,
          started_at: session.created_at,
          usage: zeroUsage,
          consumed_through: null,
        };
        value.branches[0].head = { kind: 'running', turn_id: history.id };
        value.history.range.visible_cursor = null;
        value.history.range.visible_ends = [null];
      }
    }
    if (isSource)
      for (const entry of claimedHistory) {
        value.history.turns.push(entry.turn);
        value.history.items.push(entry.item);
        value.history.range.turn_ids.push(entry.turn.id);
        value.history.range.visible_ends.push(null);
      }
    return value;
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
  await mockTurnRpc(
    page,
    async (call, socket, rpcState) => {
      switch (call.method) {
        case 'model/list':
          return {
            current: 'fixture/coding',
            choices: [
              { id: 'fixture/coding', name: 'Fixture', provider: 'fixture', current: true, recent: true },
            ],
          };
        case 'subscription/subscribe': {
          const scope = call.params.scope;
          const scopeKey = JSON.stringify(scope);
          observations.set(scopeKey, { socket, scope });
          rpcState.seed(snapshot(scope));
          return null;
        }
        case 'subscription/unsubscribe':
          observations.delete(JSON.stringify(call.params.scope));
          return null;
        case 'session/timeline': {
          const entry =
            [...entries.values()].find(({ turn }) => turn.id === call.params.turn_id) ??
            (() => {
              const value = turnFixture(
                { kind: 'session', session_id: session.id },
                [project],
                [session],
                'Retained answer for a stable selection.',
              );
              return value.history?.turns[0].id === call.params.turn_id
                ? { turn: value.history?.turns[0], item: value.history.items[0] }
                : undefined;
            })();
          if (!entry) throw new Error(`Unexpected timeline ${call.params.turn_id}`);
          return {
            range: {
              session_id: session.id,
              turn_id: entry.turn.id,
              start: 0,
              end: 1,
              before: null,
              after: null,
            },
            rows: [{ kind: 'item', item: entry.item }],
          };
        }
        case 'session/history':
          return (
            snapshot({ kind: 'session', session_id: call.params.session_id }).history ?? {
              range: {
                branch_id: call.params.branch_id,
                visible_cursor: null,
                visible_ends: [],
                messages_complete: true,
                turn_ids: [],
                before: null,
                after: null,
              },
              turns: [],
              items: [],
            }
          );
        case 'session/queue': {
          const isSource = call.params.session_id === session.id;
          assert.equal(
            call.params.branch_id,
            isSource ? session.selected_branch_id : other.selected_branch_id,
          );
          if (!isSource)
            return {
              branch_id: other.selected_branch_id,
              after: call.params.after ?? null,
              turns: [otherEntry.turn],
              items: [otherEntry.item],
              next: null,
            };
          if (call.params.after != null && !paged) {
            const entry = pending('page', 9);
            entries.set(entry.item.id, entry);
            paged = true;
          }
          const list = [...entries.values()].filter(
            ({ item, turn }) =>
              turn.state.kind === 'pending' && (call.params.after == null || item.id === 'page'),
          );
          return {
            branch_id: session.selected_branch_id,
            after: call.params.after ?? null,
            turns: list.map(({ turn }) => turn),
            items: list.map(({ item }) => item),
            next: !paged && call.params.after == null ? '8' : null,
          };
        }
        case 'session/withdraw': {
          await new Promise((resolve) => {
            completeCancel = resolve;
          });
          const entry = entries.get(call.params.input_item_id);
          entry.turn = {
            ...entry.turn,
            state: { kind: 'withdrawn', first_item: entry.item.id, at: session.created_at },
          };
          emit({ kind: 'queue_changed', session_id: session.id });
          return null;
        }
        case 'session/promote':
          await new Promise((resolve) => {
            completePromote = resolve;
          });
          return null;
        default:
          throw new Error(`Unexpected queue motion RPC: ${call.method}`);
      }
    },
    { queue: true, history: true },
  );
  return {
    session,
    add(id, order) {
      const entry = pending(id, order);
      entries.set(id, entry);
      emit({ kind: 'queue_changed', session_id: session.id });
    },
    start(id) {
      const entry = entries.get(id);
      entry.turn = {
        ...entry.turn,
        state: {
          kind: 'running',
          execution: 'conversation',
          parent: { kind: 'end_of_turn', turn_id: 'queue-a-turn' },
          started_at: session.created_at,
          usage: zeroUsage,
          consumed_through: null,
        },
      };
      (() => {
        const branch = {
          id: session.selected_branch_id,
          session_id: session.id,
          fork: null,
          head: { kind: 'running', turn_id: entry.turn.id },
        };
        for (const metadata of [...observations.values()].map(({ socket }) => fixtureMetadata(socket)))
          setFixtureBranch(metadata, branch);
        return emit({ kind: 'branches_changed', session_id: branch.session_id });
      })();
      claimedHistory.push(entry);
      emit({ kind: 'history_changed', session_id: session.id });
      emit({ kind: 'queue_changed', session_id: session.id });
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
          const answer = page.locator('.step-content');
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
          await page.getByText('Queue input q2', { exact: true }).waitFor();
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
