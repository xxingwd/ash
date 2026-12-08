import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { conversationTurn, messageItem, mockTurnConversation } from './test-helpers.js';

const root = fileURLToPath(new URL('.', import.meta.url));
const server = await createServer({ root, server: { host: '127.0.0.1', port: 0, open: false, watch: null } });
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const width of [1440, 375]) {
    for (const reading of ['following', 'scrolled', 'selected', 'focused']) {
      const page = await browser.newPage({ viewport: { width, height: 812 }, reducedMotion: 'reduce' });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      try {
        const earlier = conversationTurn('earlier');
        const parent = { kind: 'end_of_turn', turn_id: earlier.id };
        const live = conversationTurn('live', { parent, running: true });
        const turns = [earlier, live];
        const items = [
          messageItem(
            earlier.id,
            'history',
            0,
            Array.from({ length: 60 }, (_, i) => `History ${i}`).join('\n\n'),
          ),
          ...Array.from({ length: 25 }, (_, i) => messageItem(live.id, `step-${i}`, i, `Progress ${i}`)),
        ];
        const fixture = await mockTurnConversation(page, {
          session: { active_turn_id: live.id },
          turns,
          items,
        });
        await page.goto(`${server.resolvedUrls.local[0]}sessions/render-session`);
        const turn = page.locator('[data-turn="live"]');
        const status = turn.locator('.message-status');
        const process = turn.locator('.process-window');
        const geometry = () =>
          status.evaluate((node) => {
            const host = node.closest('.conversation');
            return {
              top: host.scrollTop,
              y: node.getBoundingClientRect().top,
              space: parseFloat(getComputedStyle(host, '::after').blockSize),
            };
          });
        await process.locator('[data-item="step-24"]').waitFor();
        await page.waitForFunction(() => {
          const host = document.querySelector('#conversation');
          const process = host.querySelector('[data-turn="live"] .process-window');
          return (
            host.scrollTop > 0 &&
            process.scrollTop > 0 &&
            Math.abs(host.scrollHeight - host.clientHeight - host.scrollTop) <= 1
          );
        });
        let selected;
        if (reading === 'scrolled') {
          await process.hover();
          await page.mouse.wheel(0, -120);
          await page.waitForFunction(() => {
            const host = document.querySelector('[data-turn="live"] .process-window');
            return host.scrollHeight - host.clientHeight - host.scrollTop > 100;
          });
        } else if (reading === 'selected') {
          selected = await process.getByText('Progress 23', { exact: true }).elementHandle();
          await selected.evaluate((node) => getSelection().selectAllChildren(node));
          await frames(page);
        } else if (reading === 'focused') {
          await process.evaluate((node) => node.focus({ preventScroll: true }));
        }
        const old = await geometry();
        const before = await status.elementHandle();
        turns[1] = conversationTurn(live.id, { parent });
        fixture.event({ kind: 'turn_changed', session_id: live.session_id, turn_id: live.id });
        await status.getByText('Worked').waitFor();
        await frames(page);
        assert.ok(await before.evaluate((node) => node.isConnected));
        assert.ok(
          await turn.locator('[data-item="step-24"]').evaluate((node) => !node.closest('.process-window')),
        );
        if (reading !== 'following') {
          assert.equal(
            await status.getAttribute('aria-expanded'),
            'true',
            'Keep an actively read process open',
          );
          assert.equal((await geometry()).space, 0);
          if (reading === 'focused')
            assert.ok(await process.evaluate((node) => node === document.activeElement));
          if (selected)
            assert.ok(
              await selected.evaluate((node) => {
                const selection = getSelection();
                return (
                  node.isConnected &&
                  node.contains(selection.anchorNode) &&
                  selection.toString() === 'Progress 23'
                );
              }),
              'Completion preserves the actual selection and original node',
            );
        } else {
          await process.waitFor({ state: 'hidden' });
          const after = await geometry();
          assert.ok(after.space > 100, `Only main transcript adds temporary space: ${JSON.stringify(after)}`);
          assert.ok(
            Math.abs(after.top - old.top) <= 1 && Math.abs(after.y - old.y) <= 1,
            `Completion keeps the main position and status: ${JSON.stringify({ old, after })}`,
          );
          assert.equal(await page.locator('#scroll-bottom').getAttribute('aria-hidden'), 'true');
          await page.locator('#conversation').hover({ position: { x: 10, y: 20 } });
          await page.mouse.wheel(0, 24);
          await frames(page);
          assert.ok(Math.abs((await geometry()).top - after.top) <= 1, 'A small down-scroll does not snap');
        }
        assert.deepEqual(errors, []);
      } finally {
        await page.close();
      }
    }
  }
  console.log(
    'Turn completion holds the main viewport and respects active process reading at 1440px and 375px',
  );
} finally {
  await browser?.close();
  await server.close();
}
