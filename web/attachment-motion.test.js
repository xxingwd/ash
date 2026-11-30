import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { mockTextConversation, seedRecoveryAt, waitForApp } from './test-helpers.js';

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false },
});
const finish = (list) =>
  list.evaluate((node) => {
    for (const animation of node.getAnimations({ subtree: true })) animation.finish();
  });
const file = (name) => ({ name, mimeType: 'text/plain', buffer: Buffer.from(`Attachment ${name}`) });
const names = [
  'restored-long-attachment-name.txt',
  ...['second', 'third', 'fourth'].map((position) => `${position}-long-attachment-name.txt`),
];

async function clickMovingRemove(page, row) {
  const remove = row.getByRole('button', { name: `移除 ${names[1]}`, exact: true });
  await row.evaluate((node) => {
    // All FLIP effects share one update: advance them together so the test does
    // not create overlaps by slowing only the target while its siblings move on.
    for (const animation of node.parentElement.getAnimations({ subtree: true })) {
      animation.playbackRate = 0.05;
      animation.currentTime = 30;
    }
  });
  const { x, y, width, height } = await remove.boundingBox();
  const point = { x: x + width / 2, y: y + height / 2 };
  await page.mouse.move(point.x, point.y);
  await page.mouse.down();
  try {
    const hold = await row.evaluate(async (node, point) => {
      const animation = node.getAnimations()[0];
      if (!animation) return null;
      await animation.ready;
      const time = animation.currentTime;
      const start = performance.now();
      // Native frames must advance while the actual pointer stays pressed.
      while (performance.now() - start < 40) await new Promise(requestAnimationFrame);
      return {
        paused: animation.playState === 'paused',
        unchanged: animation.currentTime === time,
        sameButton:
          document.elementFromPoint(point.x, point.y)?.closest('button') === node.querySelector('button'),
      };
    }, point);
    assert.deepEqual(hold, { paused: true, unchanged: true, sameButton: true });
  } finally {
    await page.mouse.up();
  }
  assert.equal(await row.count(), 0, 'A real click removes the moving attachment it pressed');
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
          viewport: { width, height: width === 375 ? 812 : 960 },
          colorScheme,
          reducedMotion: reduced ? 'reduce' : 'no-preference',
        });
        const errors = [];
        page.on('pageerror', (error) => errors.push(error.message));
        try {
          await mockTextConversation(page, 'A retained response for selection.');
          await seedRecoveryAt(page, server.resolvedUrls.local[0], [
            [
              'ash.input.render-project/render-session',
              {
                text: 'Existing draft',
                attachments: [{ kind: 'file', name: names[0], text: 'Restored' }],
              },
            ],
          ]);
          await page.goto(server.resolvedUrls.local[0]);
          await waitForApp(page);
          await page.evaluate(() => document.documentElement.style.setProperty('--motion-normal', '2s'));
          const list = page.locator('.composer-attachments');
          const field = page.locator('#message-input');
          const picker = page.locator('#composer input[type="file"]');
          const row = (name) => list.locator('.composer-file').filter({ hasText: name });
          const [restored, second, , fourth] = names.map(row);
          await restored.waitFor();
          assert.equal(
            await list.evaluate((node) => node.getAnimations({ subtree: true }).length),
            0,
            'Restored attachments establish a silent baseline',
          );
          const original = await restored.elementHandle();
          await field.focus();
          await field.evaluate((node) => node.setSelectionRange(3, 8));
          await picker.setInputFiles(names.slice(1).map(file));
          await fourth.waitFor();
          const fourthNode = await fourth.elementHandle();
          const entrances = await list.evaluate((node) =>
            [...node.children].slice(1).map((row) => {
              const animation = row.getAnimations()[0];
              if (!animation) return null;
              animation.pause();
              animation.currentTime = Number(animation.effect.getTiming().duration) / 2;
              return Number(getComputedStyle(row).opacity);
            }),
          );
          if (reduced) assert.deepEqual(entrances, [null, null, null]);
          else
            assert.ok(
              entrances.every((opacity) => opacity > 0 && opacity < 1),
              'Each file in a multi-select keeps its own fade',
            );
          assert.ok(await original.evaluate((node) => node.isConnected));
          assert.deepEqual(
            await field.evaluate((node) => ({
              value: node.value,
              start: node.selectionStart,
              end: node.selectionEnd,
              active: node === document.activeElement,
            })),
            { value: 'Existing draft', start: 3, end: 8, active: true },
            'Adding files retains the real draft field, focus and caret',
          );
          await finish(list);
          await page.evaluate(() => document.documentElement.style.removeProperty('--motion-normal'));
          const positions = () =>
            list.evaluate((node) =>
              [...node.children].map((row) => {
                const { x, y } = row.getBoundingClientRect();
                return { x, y };
              }),
            );
          const before = await positions();
          // DOM activation leaves the text field focused while exercising the real remove handler.
          await restored
            .getByRole('button', { name: `移除 ${names[0]}`, exact: true })
            .evaluate((node) => node.click());
          assert.equal(await restored.count(), 0, 'Removal is immediate, without an exit ghost');
          assert.ok(await fourthNode.evaluate((node) => node.isConnected));
          if (width === 375) {
            assert.deepEqual(
              await positions(),
              before.slice(1),
              'Bottom-anchored single-column survivors do not move',
            );
            assert.equal(await list.evaluate((node) => node.getAnimations({ subtree: true }).length), 0);
            const add = page.getByRole('button', { name: '添加文件', exact: true });
            assert.ok(
              await add.evaluate((node) => {
                const { x, y, width, height } = node.getBoundingClientRect();
                return document.elementFromPoint(x + width / 2, y + height / 2)?.closest('button') === node;
              }),
              'Settling attachments never cover the footer button',
            );
          } else if (!reduced) {
            const flip = await fourth.evaluate((node) => node.getAnimations()[0]?.effect.getKeyframes());
            assert.ok(flip[0].transform.startsWith('translate('));
          }
          assert.equal(await field.inputValue(), 'Existing draft');
          assert.ok(await field.evaluate((node) => node === document.activeElement));
          if (width === 1440 && !reduced) await clickMovingRemove(page, second);
          await list.evaluate((node) =>
            node.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })),
          );
          assert.equal(
            await list.evaluate((node) => node.getAnimations({ subtree: true }).length),
            0,
            'Reader gestures cancel owned effects',
          );

          await picker.setInputFiles({
            name: 'pixel.png',
            mimeType: 'image/png',
            buffer: Buffer.from(
              'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=',
              'base64',
            ),
          });
          const image = list.locator('.composer-image');
          await image.waitFor();
          assert.equal(await image.locator('img').getAttribute('alt'), '待发送图片');
          await image.getByRole('button', { name: '移除图片', exact: true }).evaluate((node) => node.click());
          assert.equal(await image.count(), 0);
          await finish(list);

          // A conditional list can disappear and return without disposing its composer.
          // Old hosts must release their listeners; only the current host may interrupt motion.
          const oldList = await list.elementHandle();
          await list.locator('button').evaluateAll((buttons) => buttons.forEach((button) => button.click()));
          await list.waitFor({ state: 'detached' });
          await page.evaluate(() => document.documentElement.style.setProperty('--motion-normal', '2s'));
          await picker.setInputFiles(file('remounted.txt'));
          await list.getByText('remounted.txt', { exact: true }).waitFor();
          assert.ok(await oldList.evaluate((node) => !node.isConnected));
          const activeCount = () => list.evaluate((node) => node.getAnimations({ subtree: true }).length);
          assert.equal(await activeCount(), reduced ? 0 : 1, 'A returning host binds to its new rows');
          await oldList.evaluate((node) => node.dispatchEvent(new WheelEvent('wheel', { bubbles: true })));
          assert.equal(
            await activeCount(),
            reduced ? 0 : 1,
            'A detached host no longer cancels current motion',
          );
          await list.evaluate((node) => node.dispatchEvent(new WheelEvent('wheel', { bubbles: true })));
          assert.equal(await activeCount(), 0, 'The current host still interrupts motion');
          await page.evaluate(() => document.documentElement.style.removeProperty('--motion-normal'));

          // New scopes replace their baseline silently and cancel old effects even when rows remain.
          await picker.setInputFiles(file('last.txt'));
          await list.getByText('last.txt', { exact: true }).waitFor();
          await page.evaluate(async () => {
            const { ui, projectRegistry } = await import('/src/store.ts');
            const { actions } = await import('/src/actions.ts');
            const project = projectRegistry.get(ui.opened.projectId);
            if (!project) throw new Error('The fixture project must be loaded');
            actions.openProject(project);
          });
          await list.waitFor({ state: 'detached' });
          assert.ok(
            await fourthNode.evaluate((node) => !node.isConnected && node.getAnimations().length === 0),
          );
          assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
          assert.deepEqual(errors, []);
        } finally {
          await page.close();
        }
      }
  console.log(
    'Attachment motion passes: simultaneous fades, bottom-anchored layout, reliable clicks while settling, original nodes, draft/caret/focus, interruption and reduced motion in both themes/sizes.',
  );
} finally {
  await browser?.close();
  await server.close();
}
