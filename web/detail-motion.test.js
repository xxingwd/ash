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
  server: { host: '127.0.0.1', port: 0, open: false },
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const finish = (node) =>
  node.evaluate((element) => {
    for (const animation of element.getAnimations()) animation.finish();
  });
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
          const turn = conversationTurn('detail-motion', { running: true });
          const text = Array(12).fill('Stable detail paragraph.').join('\n\n');
          const thought = conversationItem(turn.id, 'detail-thought', 1, {
            kind: 'reasoning',
            text,
            elapsed_seconds: 2,
            finished: true,
          });
          const summary = conversationItem(turn.id, 'detail-summary', 2, {
            kind: 'summary',
            phase: 'finished',
            text,
          });
          const tool = conversationItem(turn.id, 'detail-tool', 3, {
            kind: 'tool',
            call_id: 'call',
            name: 'bash',
            phase: 'finished',
            description: 'pwd',
            resource: null,
            waiting_for_agent: false,
          });
          const details = [
            { ...thought, body: { kind: 'reasoning', text, elapsed_seconds: 2 } },
            {
              ...summary,
              body: {
                kind: 'summary',
                progress: {
                  kind: 'finished',
                  text,
                  elapsed_seconds: 1,
                  covered: { kind: 'end_of_turn', turn_id: turn.id },
                },
              },
            },
            {
              ...tool,
              body: {
                kind: 'tool',
                call_id: 'call',
                name: 'bash',
                input: { command: 'pwd' },
                result: { Ok: { text, attachments: [] } },
              },
            },
          ];
          await mockTurnConversation(page, {
            session: { active_turn_id: turn.id },
            turns: [turn],
            items: [thought, summary, tool, messageItem(turn.id, 'detail-final', 4, 'Final answer')],
            details,
          });
          await page.goto(server.resolvedUrls.local[0]);
          await page.locator('[data-turn="detail-motion"]').waitFor();
          await page.evaluate(() => {
            document.documentElement.style.setProperty('--motion-normal', '2s');
            document.documentElement.style.setProperty('--motion-fast', '2s');
          });
          const entry = page.locator('[data-turn="detail-motion"]');
          const group = entry.locator('[data-process-group]');
          const groupControl = group.getByRole('button', { name: /过程分组/ });
          if ((await groupControl.getAttribute('aria-expanded')) === 'false') await groupControl.click();
          await entry.locator('[data-item="detail-tool"]').waitFor();
          for (const [id, selector] of [
            ['detail-thought', '.disclosure-trigger'],
            ['detail-summary', '.disclosure-trigger'],
            ['detail-tool', '.tool-name'],
          ]) {
            const control = entry.locator(`[data-item="${id}"] ${selector}`);
            await control.evaluate((node) => node.click());
            const contentId = await control.getAttribute('aria-controls');
            const content = page.locator(`[id="${contentId}"]`);
            await content.waitFor({ state: 'attached' });
            await content.locator('.markdown-host, .tool-text').first().waitFor();
            const root = await content.elementHandle();
            const geometry = await content.evaluate((node) => {
              const animation = node.getAnimations()[0];
              if (!animation) return null;
              animation.pause();
              animation.currentTime = 0;
              const start = node.getBoundingClientRect().height;
              animation.currentTime = Number(animation.effect.getTiming().duration) / 2;
              const middle = node.getBoundingClientRect().height;
              animation.currentTime = Number(animation.effect.getTiming().duration);
              const end = node.getBoundingClientRect().height;
              const extra = document.createElement('p');
              extra.style.height = '120px';
              node.firstElementChild.append(extra);
              const grown = node.getBoundingClientRect().height;
              extra.remove();
              animation.finish();
              return { start, middle, end, grown };
            });
            if (reduced) assert.equal(geometry, null);
            else {
              assert.ok(
                geometry.middle > geometry.start && geometry.middle < geometry.end,
                `${id} interpolates disclosure height`,
              );
              assert.ok(geometry.grown > geometry.end + 100, `${id} accommodates late layout growth`);
            }
            await frames(page);
            const originalText = await content.locator('.markdown-host, .tool-text').first().elementHandle();
            await control.focus();
            await control.press('Enter');
            assert.equal(await control.getAttribute('aria-expanded'), 'false');
            if (!reduced) {
              assert.equal(await content.getAttribute('inert'), '');
              assert.equal(await content.getAttribute('aria-hidden'), 'true');
              assert.ok(
                await root.evaluate((node) => node.isConnected),
                'exit content is retained during animation',
              );
              await control.press('Enter');
              assert.ok(
                await originalText.evaluate((node) => node.isConnected),
                'rapid reversal retains detail DOM',
              );
              await finish(content);
              await frames(page);
              await control.press('Enter');
              await finish(content);
            }
            await content.waitFor({ state: 'detached' });
            assert.ok(
              await control.evaluate((node) => node === document.activeElement),
              'closing retains trigger focus',
            );
          }
          assert.deepEqual(errors, []);
        } finally {
          await page.close();
        }
      }
  // A paused live process must not start following after a detail opens and
  // a later Item overview changes. Exercise the real group viewport and lease.
  {
    const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
    try {
      const turn = conversationTurn('reading-motion', { running: true });
      const items = Array.from({ length: 30 }, (_, index) =>
        conversationItem(turn.id, `tool-${index}`, index, {
          kind: 'tool',
          call_id: `call-${index}`,
          name: 'bash',
          phase: 'finished',
          description: `echo ${index}`,
          resource: null,
          waiting_for_agent: false,
        }),
      );
      const last = items.at(-1);
      const details = [
        {
          ...last,
          body: {
            kind: 'tool',
            call_id: last.body.call_id,
            name: 'bash',
            input: { command: 'echo 29' },
            result: { Ok: { text: Array(80).fill('Output').join('\n'), attachments: [] } },
          },
        },
      ];
      const fixture = await mockTurnConversation(page, {
        session: { active_turn_id: turn.id },
        turns: [turn],
        items,
        details,
      });
      await page.goto(server.resolvedUrls.local[0]);
      const entry = page.locator('[data-turn="reading-motion"]');
      const group = entry.locator('[data-process-group]');
      await group.waitFor();
      const button = group.getByRole('button', { name: /过程分组/ });
      if ((await button.getAttribute('aria-expanded')) === 'false') await button.click();
      const viewport = entry.locator('.process-window');
      await viewport.waitFor();
      await viewport.evaluate((node) => {
        node.scrollTop = node.scrollHeight;
      });
      const lastTool = entry.locator('[data-item="tool-29"] .tool-name');
      await lastTool.waitFor();
      await lastTool.click();
      await entry.locator('[data-item="tool-29"] .tool-text').first().waitFor();
      await viewport.evaluate((node) => {
        node.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -50 }));
        node.scrollTop = Math.max(1, node.scrollTop - 80);
        node.dispatchEvent(new Event('scroll'));
      });
      await frames(page);
      const top = await viewport.evaluate((node) => node.scrollTop);
      const updated = { ...last, body: { ...last.body, description: 'echo 29 updated' } };
      items[29] = updated;
      fixture.event({
        kind: 'items_changed',
        session_id: 'render-session',
        turn_id: turn.id,
        item_ids: [updated.id],
      });
      await entry.getByText('echo 29 updated', { exact: true }).waitFor();
      await frames(page);
      assert.equal(
        await viewport.evaluate((node) => node.scrollTop),
        top,
        'passive tool update preserves paused reading position',
      );
    } finally {
      await page.close();
    }
  }
  console.log(
    'Native detail motion: reasoning, summary and tool disclosure presence, reversal, focus and reduced motion pass',
  );
} finally {
  await browser?.close();
  await server.close();
}
