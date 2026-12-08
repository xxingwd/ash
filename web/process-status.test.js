// Real components with isolated Vite and a mocked JSON-RPC connection.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { conversationTurn, messageItem, mockTurnConversation, toolItem, waitForApp } from './test-helpers.js';

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false, watch: null },
});
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const viewport of [
    { width: 1440, height: 960 },
    { width: 375, height: 812 },
    { width: 320, height: 568 },
    { width: 812, height: 375 },
  ]) {
    for (const colorScheme of ['light', 'dark']) {
      const reduced = colorScheme === 'dark';
      const page = await browser.newPage({
        viewport,
        colorScheme,
        hasTouch: viewport.width !== 1440,
        reducedMotion: reduced ? 'reduce' : 'no-preference',
      });
      const turn = conversationTurn('running', { running: true });
      const makeCommand = (phase) =>
        toolItem(turn.id, 'bash', 1, {
          name: 'bash',
          description: 'cargo test',
          phase,
          input: { command: 'cargo test' },
        });
      const { item, detail } = makeCommand('preparing');
      const formatCommand = `cargo fmt --check ${' --manifest-path crates/ash-web/Cargo.toml'.repeat(3)}`;
      const makeFormatter = (phase) =>
        toolItem(turn.id, 'finished', 2, {
          name: 'bash',
          description: formatCommand,
          phase,
          input: { command: formatCommand },
          result: phase === 'finished' ? { Ok: { text: 'Formatter finished', attachments: [] } } : null,
        });
      const finished = makeFormatter('finished');
      const items = [
        messageItem(turn.id, 'input', 0, 'Run the checks', { source: { kind: 'user' } }),
        item,
        finished.item,
      ];
      const groupRead = Promise.withResolvers();
      const releaseGroup = Promise.withResolvers();
      const fixture = await mockTurnConversation(page, {
        session: { active_turn_id: turn.id },
        turns: [turn],
        items,
        details: [detail, finished.detail],
        async handle({ method }) {
          if (method === 'session/groupItems') {
            groupRead.resolve();
            await releaseGroup.promise;
          }
        },
      });
      await page.goto(`${server.resolvedUrls.local[0]}sessions/render-session`);
      await waitForApp(page);
      const win = page.locator('[data-turn="running"] .process-window');
      const group = win.locator('[data-process-group]');
      const trigger = group.locator(':scope > button');
      const frame = group.locator('.process-frame');
      const reads = (method) => fixture.sockets.calls.filter((call) => call.method === method).length;
      await trigger.getByText('Bash', { exact: true }).waitFor();
      assert.ok(await trigger.getByText(formatCommand, { exact: true }).isVisible());
      const animated = trigger.locator('.text-shimmer');
      assert.equal(await animated.count(), 1, 'all labels share one shine');
      const sweep = await animated.evaluate((node) => {
        const animation = node.getAnimations().find((value) => value.animationName === 'ash-text-shimmer');
        if (!animation) return null;
        animation.pause();
        const duration = Number(animation.effect.getTiming().duration);
        const positions = [0, 0.25, 0.5, 0.75, 0.99].map((time) => {
          animation.currentTime = duration * time;
          return Number.parseFloat(getComputedStyle(node).backgroundPositionX);
        });
        animation.play();
        return positions;
      });
      if (reduced) assert.equal(sweep, null);
      else assert.deepEqual(sweep.slice(0, 4), [100, 75, 50, 25], 'the enlarged gradient moves right only');
      assert.equal(await trigger.getAttribute('aria-expanded'), 'false');
      assert.ok(await win.isVisible(), 'the shared viewport remains visible with a collapsed group');
      assert.ok(!(await frame.isVisible()));
      assert.equal(reads('session/groupItems'), 0);

      const original = await trigger.elementHandle();
      await trigger.focus();
      const publish = () =>
        fixture.event({ kind: 'timeline_changed', session_id: 'render-session', turn_id: turn.id });
      items[1] = makeCommand('running').item;
      items[2] = makeFormatter('running').item;
      publish();
      await trigger.getByText(formatCommand, { exact: true }).waitFor();
      await page.waitForFunction(() => {
        const row = document.querySelector('[data-process-group] > button .tool-card-header');
        return getComputedStyle(row).maskImage.includes('linear-gradient');
      });
      assert.deepEqual(
        await trigger.evaluate((button) => {
          const row = button.querySelector('.tool-card-header');
          const preview = row.querySelector('.tool-preview');
          const name = row.firstElementChild;
          const icon = button.querySelector('svg');
          const rect = (node) => node.getBoundingClientRect();
          return {
            clipped: preview.scrollWidth > preview.clientWidth,
            nowrap: getComputedStyle(row).whiteSpace === 'nowrap',
            sameLine:
              Math.abs(rect(name).top + rect(name).bottom - (rect(preview).top + rect(preview).bottom)) <= 2,
            arrowOutsideMask:
              !row.contains(icon) &&
              rect(icon).left >= rect(preview).right - 1 &&
              rect(icon).right <= rect(button).right + 1,
            tooltip: row.querySelector('.tool-summary-text').title,
          };
        }),
        { clipped: true, nowrap: true, sameLine: true, arrowOutsideMask: true, tooltip: formatCommand },
      );
      items[2] = finished.item;
      publish();
      await trigger.getByText('Bash', { exact: true }).waitFor();
      assert.doesNotMatch(await trigger.innerText(), /次工具调用|已完成/);
      assert.ok(await trigger.getByText(formatCommand, { exact: true }).isVisible());
      assert.equal(await trigger.getAttribute('aria-expanded'), 'false');
      assert.equal(await animated.count(), 1, 'the earlier command keeps the group active');
      assert.ok(await original.evaluate((node) => node.isConnected && node === document.activeElement));
      assert.equal(reads('session/groupItems'), 0);

      await trigger.press('Enter');
      assert.equal(await trigger.getAttribute('aria-expanded'), 'true');
      await groupRead.promise;
      assert.equal(await group.getByText('正在加载…', { exact: true }).count(), 0);
      releaseGroup.resolve();
      await group.locator('[data-item="bash"] .tool-name').waitFor();
      const inner = group.locator('[data-item="bash"] .tool-card-header');
      assert.ok((await inner.getAttribute('class')).includes('text-shimmer'));
      assert.ok(await inner.getByText('cargo test', { exact: true }).isVisible());
      const rowStyle = (row) =>
        row.evaluate((node) => {
          const style = getComputedStyle(node);
          const description = getComputedStyle(node.querySelector('.tool-summary-text'));
          return [style.fontSize, style.columnGap, style.lineHeight, description.fontFamily];
        });
      assert.deepEqual(await rowStyle(trigger.locator('.tool-card-header')), await rowStyle(inner));
      const rowUnit = await win.evaluate((node) => Number.parseFloat(getComputedStyle(node).lineHeight));
      for (const row of [trigger, inner, inner.locator('.tool-name')]) {
        assert.equal((await row.boundingBox()).height, rowUnit, 'compact controls fit one process row');
      }
      assert.equal(await inner.evaluate((node) => getComputedStyle(node).maskImage), 'none');
      assert.equal(reads('session/groupItems'), 1);
      assert.equal(reads('session/itemDetail'), 0);
      const originalTool = group.locator('[data-item="finished"]');
      await originalTool.getByRole('button', { name: 'Bash', exact: true }).click();
      await originalTool.getByText('Formatter finished', { exact: true }).waitFor();
      assert.equal(reads('session/itemDetail'), 1);
      await group.evaluate(async (node) => {
        const slides = node
          .getAnimations({ subtree: true })
          .filter((animation) => animation.effect.getTiming().iterations === 1);
        await Promise.all(slides.map((animation) => animation.finished));
      });
      const outer = page.locator('.message-status-toggle');
      for (const [control, selector] of [
        [outer, '[class*="_disclosure_"]'],
        [trigger, '.process-frame'],
      ]) {
        const click = (opening) =>
          control.evaluate(
            (button, { selector, opening }) => {
              const frame = button.parentElement.querySelector(selector);
              const height = () => frame.getBoundingClientRect().height;
              const parentHeight = () => frame.parentElement.getBoundingClientRect().height;
              button.focus();
              const before = height();
              button.click();
              const slide = frame.getAnimations()[0];
              if (!slide) return { animated: false, hidden: frame.hidden, inert: frame.inert };
              slide.pause();
              const duration = Number(slide.effect.getTiming().duration);
              slide.currentTime = 0;
              const start = height();
              slide.currentTime = duration / 2;
              const middle = height();
              const parentMiddle = parentHeight();
              slide.currentTime = duration * 0.99;
              const end = height();
              const parentEnd = parentHeight();
              slide.currentTime = duration / 2;
              return {
                animated: true,
                hidden: frame.hidden,
                inert: frame.inert,
                continuous: Math.abs(start - before) < 1,
                sliding: opening ? start < middle && middle < end : start > middle && middle > end,
                inFlow: Math.abs(parentEnd - parentMiddle - (end - middle)) < 1,
              };
            },
            { selector, opening },
          );
        const finish = () =>
          control.evaluate((button, selector) => {
            for (const slide of button.parentElement.querySelector(selector).getAnimations()) slide.finish();
          }, selector);
        const expected = (opening) => ({
          animated: !reduced,
          hidden: reduced && !opening,
          inert: !reduced && !opening,
          ...(!reduced && { continuous: true, sliding: true, inFlow: true }),
        });
        assert.deepEqual(await click(false), expected(false));
        if (!reduced) assert.equal(await group.locator('[data-item="finished"]').count(), 1);
        await finish();
        await frame.waitFor({ state: 'hidden' });
        assert.deepEqual(await click(true), expected(true));
        if (!reduced) {
          assert.deepEqual(await click(false), expected(false));
          assert.deepEqual(await click(true), expected(true));
        }
        await finish();
        await group.locator('[data-item="bash"] .tool-name').waitFor();
      }
      await trigger.click();
      items[1] = makeCommand('finished').item;
      publish();
      await animated.waitFor({ state: 'detached' });
      await trigger.getByText('2 次工具调用', { exact: true }).waitFor();
      assert.ok(
        await trigger.evaluate((button) => {
          const label = button.querySelector('.tool-preview').firstElementChild.getBoundingClientRect();
          const arrow = button.querySelector('svg').getBoundingClientRect();
          const gap = parseFloat(getComputedStyle(button).columnGap);
          return (
            Math.abs(arrow.left - label.right - gap) <= 1 &&
            button.getBoundingClientRect().width < button.parentElement.getBoundingClientRect().width
          );
        }),
        'the arrow follows the summary text without stretching the button to fill the row',
      );
      assert.equal(await trigger.getByText(formatCommand, { exact: true }).count(), 0);
      await page.close();
    }
  }
  console.log(
    'Running groups share tool typography and shimmer, fade overflow, then show stats; disclosures slide in flow',
  );
} finally {
  await browser?.close();
  await server.close();
}
